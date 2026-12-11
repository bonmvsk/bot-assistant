//! MCP client: connects to the user's MCP servers (stdio or Streamable HTTP),
//! exposes the tools they ticked to the voice model, and forwards calls.

use anyhow::{Context, Result, anyhow, bail};
use gemini_live::FunctionDeclaration;
use jarvis_core::config::{McpSecret, McpServer};
use jarvis_core::mcp_schema::{convert_input_schema, function_name, restore_args};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

type Client = RunningService<RoleClient, ()>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest tool output passed back to the model.
const MAX_TEXT: usize = 6000;

#[derive(Debug, Clone)]
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub description: String,
    pub fn_name: String,
    parameters: Option<Value>,
    json_props: Vec<String>,
}

struct Conn {
    client: Client,
    tools: Vec<McpTool>,
}

/// Live connections to all enabled MCP servers.
pub struct McpHub {
    conns: Vec<Conn>,
}

async fn connect(server: &McpServer, secret: &McpSecret) -> Result<Client> {
    let fut = async {
        match server.transport.as_str() {
            "http" => {
                let url = server.url.trim();
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    bail!("URL ต้องขึ้นต้นด้วย http:// หรือ https://");
                }
                let mut cfg = StreamableHttpClientTransportConfig::with_uri(url.to_string());
                let mut headers = HashMap::new();
                for (k, v) in &secret.headers {
                    if k.eq_ignore_ascii_case("authorization") {
                        let token = v.trim();
                        let token = token.strip_prefix("Bearer ").unwrap_or(token);
                        cfg = cfg.auth_header(token.to_string());
                    } else {
                        headers.insert(
                            reqwest::header::HeaderName::from_bytes(k.trim().as_bytes())
                                .with_context(|| format!("ชื่อ header ไม่ถูกต้อง: {k}"))?,
                            reqwest::header::HeaderValue::from_str(v.trim())
                                .with_context(|| format!("ค่า header {k} ไม่ถูกต้อง"))?,
                        );
                    }
                }
                cfg = cfg.custom_headers(headers);
                let transport = StreamableHttpClientTransport::from_config(cfg);
                ().serve(transport).await.map_err(|e| anyhow!("{e}"))
            }
            _ => {
                if server.command.trim().is_empty() {
                    bail!("ยังไม่ได้ใส่คำสั่ง (command)");
                }
                // `cmd /C` so npx/uvx (.cmd shims) and PATH lookups work on Windows.
                #[cfg(windows)]
                let mut cmd = {
                    let mut c = tokio::process::Command::new("cmd");
                    c.arg("/C").arg(server.command.trim());
                    // No console window popping up from the GUI app.
                    c.creation_flags(0x0800_0000);
                    c
                };
                #[cfg(not(windows))]
                let mut cmd = tokio::process::Command::new(server.command.trim());
                cmd.args(&server.args).envs(&secret.env);
                let (transport, _stderr) = TokioChildProcess::builder(cmd)
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .with_context(|| format!("เริ่มโปรแกรม {} ไม่ได้", server.command))?;
                ().serve(transport).await.map_err(|e| anyhow!("{e}"))
            }
        }
    };
    tokio::time::timeout(CONNECT_TIMEOUT, fut)
        .await
        .map_err(|_| anyhow!("เชื่อมต่อ MCP '{}' นานเกิน 20 วินาที", server.name))?
}

async fn list_tools(server: &McpServer, client: &Client) -> Result<Vec<McpTool>> {
    let tools = tokio::time::timeout(CONNECT_TIMEOUT, client.list_all_tools())
        .await
        .map_err(|_| anyhow!("อ่านรายการ tools นานเกินไป"))?
        .map_err(|e| anyhow!("{e}"))?;
    Ok(tools
        .iter()
        .filter_map(|t| {
            let v = serde_json::to_value(t).ok()?;
            let name = v["name"].as_str()?.to_string();
            let converted = convert_input_schema(&v["inputSchema"]);
            Some(McpTool {
                server: server.name.clone(),
                fn_name: function_name(&server.name, &name),
                description: v["description"].as_str().unwrap_or("").to_string(),
                name,
                parameters: converted.parameters,
                json_props: converted.json_string_props,
            })
        })
        .collect())
}

/// Connect once to list a server's tools (settings "test" button). Returns (name, description).
pub async fn probe(server: &McpServer, secret: &McpSecret) -> Result<Vec<(String, String)>> {
    let client = connect(server, secret).await?;
    let tools = list_tools(server, &client).await;
    let _ = client.cancel().await;
    Ok(tools?
        .into_iter()
        .map(|t| (t.name, t.description))
        .collect())
}

impl McpHub {
    /// Connect to every enabled server that has at least one allowed tool.
    /// Returns the hub plus one status line per server (ok, message).
    pub async fn connect(
        servers: &[McpServer],
        secrets: &BTreeMap<String, McpSecret>,
    ) -> (Self, Vec<(String, bool, String)>) {
        let wanted: Vec<&McpServer> = servers
            .iter()
            .filter(|s| s.enabled && !s.allowed_tools.is_empty())
            .collect();
        let empty = McpSecret::default();
        let attempts = wanted.iter().map(|s| async {
            let secret = secrets.get(&s.name).unwrap_or(&empty);
            let res = async {
                let client = connect(s, secret).await?;
                let all = list_tools(s, &client).await?;
                let tools: Vec<McpTool> = all
                    .into_iter()
                    .filter(|t| s.allowed_tools.contains(&t.name))
                    .collect();
                Ok::<_, anyhow::Error>(Conn { client, tools })
            }
            .await;
            (s.name.clone(), res)
        });
        let mut conns = Vec::new();
        let mut status = Vec::new();
        for (name, res) in futures_util::future::join_all(attempts).await {
            match res {
                Ok(c) => {
                    status.push((name, true, format!("{} tools", c.tools.len())));
                    conns.push(c);
                }
                Err(e) => status.push((name, false, format!("{e:#}"))),
            }
        }
        (Self { conns }, status)
    }

    pub fn tool_count(&self) -> usize {
        self.conns.iter().map(|c| c.tools.len()).sum()
    }

    pub fn declarations(&self) -> Vec<FunctionDeclaration> {
        self.conns
            .iter()
            .flat_map(|c| c.tools.iter())
            .map(|t| FunctionDeclaration {
                name: t.fn_name.clone(),
                description: format!("[MCP {}] {}", t.server, t.description.chars().take(900).collect::<String>()),
                parameters: t.parameters.clone(),
            })
            .collect()
    }

    pub fn handles(&self, fn_name: &str) -> bool {
        self.find(fn_name).is_some()
    }

    fn find(&self, fn_name: &str) -> Option<(&Conn, &McpTool)> {
        self.conns
            .iter()
            .find_map(|c| c.tools.iter().find(|t| t.fn_name == fn_name).map(|t| (c, t)))
    }

    pub async fn call(&self, fn_name: &str, args: &Value) -> Result<Value> {
        let (conn, tool) = self.find(fn_name).context("ไม่พบ MCP tool นี้")?;
        let args = restore_args(args, &tool.json_props);
        let params = serde_json::from_value(json!({"name": tool.name, "arguments": args}))
            .context("สร้างคำขอ MCP ไม่ได้")?;
        let result = tokio::time::timeout(CALL_TIMEOUT, conn.client.call_tool(params))
            .await
            .map_err(|_| anyhow!("MCP tool {} ทำงานนานเกิน 60 วินาที", tool.name))?
            .map_err(|e| anyhow!("{e}"))?;
        let v = serde_json::to_value(&result)?;
        let text: Vec<String> = v["content"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| match i["type"].as_str() {
                        Some("text") => i["text"].as_str().map(str::to_string),
                        Some(other) => Some(format!("[{other}]")),
                        None => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut text = text.join("\n");
        if text.chars().count() > MAX_TEXT {
            text = format!("{}… (ตัดเหลือ {MAX_TEXT} ตัวอักษร)", text.chars().take(MAX_TEXT).collect::<String>());
        }
        let mut out = json!({"ok": v["isError"] != true, "text": text});
        if let Some(sc) = v.get("structuredContent").filter(|s| !s.is_null()) {
            if sc.to_string().len() <= MAX_TEXT {
                out["structured"] = sc.clone();
            }
        }
        Ok(out)
    }

    pub async fn shutdown(self) {
        for c in self.conns {
            let _ = c.client.cancel().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Talks to Home Assistant's MCP server. Run with:
    /// `HA_URL=... HA_TOKEN=... cargo test -p jarvis-desktop live_mcp -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_mcp_lists_ha_tools() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let (Ok(url), Ok(token)) = (std::env::var("HA_URL"), std::env::var("HA_TOKEN")) else {
            return;
        };
        let server = McpServer {
            name: "ha".into(),
            transport: "http".into(),
            url: format!("{}/api/mcp", url.trim_end_matches('/')),
            ..Default::default()
        };
        let mut secret = McpSecret::default();
        secret.headers.insert("Authorization".into(), format!("Bearer {token}"));
        let tools = probe(&server, &secret).await.unwrap();
        for (n, d) in &tools {
            println!("{n}: {}", d.chars().take(80).collect::<String>());
        }
        assert!(!tools.is_empty());

        // Schema conversion works for every tool, and a read-only tool can be called.
        let server = McpServer {
            allowed_tools: tools.iter().map(|(n, _)| n.clone()).collect(),
            ..server
        };
        let secrets: BTreeMap<String, McpSecret> = [("ha".to_string(), secret)].into();
        let (hub, status) = McpHub::connect(&[server], &secrets).await;
        println!("status: {status:?}");
        let decls = hub.declarations();
        println!("{}", serde_json::to_string(&decls.iter().map(|d| &d.parameters).collect::<Vec<_>>()).unwrap().chars().take(1500).collect::<String>());
        if let Some(d) = decls.iter().find(|d| d.name.contains("getlivecontext")) {
            let r = hub.call(&d.name, &json!({})).await.unwrap();
            println!("GetLiveContext ok={} text={}", r["ok"], r["text"].as_str().unwrap_or("").chars().take(300).collect::<String>());
        }
        hub.shutdown().await;
    }
}
