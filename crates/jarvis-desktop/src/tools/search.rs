//! Web search through a second, short-lived Gemini Live session.
//!
//! The main model (e.g. gemini-3.8-live) cannot use Google Search on this API key's
//! project (no search-grounding quota), but the 2.5 native-audio Live model can. So
//! `web_search` opens a session to that model with Google Search on, asks the
//! question as text, collects the answer from the output transcription plus the
//! grounding sources, closes it, and hands the result back to the main model, which
//! answers the user in its own voice.

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use gemini_live::{ClientContent, ClientMessage, Content, Empty, GenerationConfig, Setup, Tool};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

/// Live model that has Google Search on this kind of key.
pub const DEFAULT_SEARCH_MODEL: &str = "gemini-2.5-flash-native-audio-preview-12-2025";
const TIMEOUT: Duration = Duration::from_secs(25);
const MAX_SOURCES: usize = 6;

#[derive(Clone)]
pub struct WebSearch {
    api_key: String,
    model: String,
}

impl WebSearch {
    pub fn new(api_key: &str, model: &str) -> Self {
        let model = model.trim();
        Self {
            api_key: api_key.trim().to_string(),
            model: if model.is_empty() { DEFAULT_SEARCH_MODEL.into() } else { model.into() },
        }
    }

    fn setup(&self) -> Setup {
        let today = chrono::Local::now().format("%Y-%m-%d (%A) %H:%M").to_string();
        Setup {
            model: format!("models/{}", self.model),
            // Native-audio models only answer in audio; the text comes from the
            // output transcription.
            generation_config: Some(GenerationConfig {
                response_modalities: vec!["AUDIO".into()],
                ..Default::default()
            }),
            system_instruction: Some(Content::system(format!(
                "คุณเป็นผู้ช่วยค้นข้อมูลให้ผู้ช่วยเสียงอีกตัว วันนี้คือ {today} (เวลาประเทศไทย) \
ค้นด้วย Google Search ทุกครั้งก่อนตอบ ห้ามตอบจากความจำ \
ตอบเป็นภาษาไทยสั้นที่สุด ไม่เกิน 3 ประโยค เฉพาะข้อเท็จจริงที่ตอบคำถาม: ตัวเลข ชื่อ วันที่ \
ไม่ต้องทักทาย ไม่ต้องเกริ่น ไม่ต้องอ่านชื่อเว็บไซต์ \
ถ้าค้นไม่พบหรือไม่แน่ใจ ให้บอกตรงๆ ว่าไม่พบ ห้ามเดา"
            ))),
            tools: vec![Tool { google_search: Some(Empty {}), ..Default::default() }],
            output_audio_transcription: Some(Empty {}),
            ..Default::default()
        }
    }

    pub async fn search(&self, query: &str) -> Result<Value> {
        let query = query.trim();
        if query.is_empty() {
            bail!("ไม่ได้ระบุสิ่งที่จะค้นหา");
        }
        let started = std::time::Instant::now();
        let mut ws = crate::backend::session::connect(&self.api_key, self.setup())
            .await
            .with_context(|| format!("เปิดการค้นหาด้วย {} ไม่ได้", self.model))?;
        ws.send(Message::text(
            ClientMessage::ClientContent(ClientContent {
                turns: vec![Content::user_text(query)],
                turn_complete: true,
            })
            .to_json(),
        ))
        .await?;

        let mut answer = String::new();
        let mut sources: Vec<(String, String)> = Vec::new();
        let mut queries: Vec<String> = Vec::new();
        let collect = async {
            // After the words are done, grounding sources may still trickle in: wait a
            // moment for them instead of closing at once.
            let mut grace: Option<tokio::time::Instant> = None;
            loop {
                let next = match grace {
                    Some(until) => match tokio::time::timeout_at(until, ws.next()).await {
                        Ok(m) => m,
                        Err(_) => break,
                    },
                    None => ws.next().await,
                };
                let Some(msg) = next else { break };
                let text = match msg? {
                    Message::Text(t) => t.as_str().to_string(),
                    Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                    Message::Close(f) => {
                        let reason = f.map(|f| f.reason.to_string()).unwrap_or_default();
                        if answer.trim().is_empty() {
                            return Err(anyhow!("การค้นหาถูกปิดก่อนได้คำตอบ: {reason}"));
                        }
                        break;
                    }
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                let sc = &v["serverContent"];
                if let Some(t) = sc["outputTranscription"]["text"].as_str() {
                    answer.push_str(t);
                }
                collect_grounding(&sc["groundingMetadata"], &mut sources, &mut queries);
                if std::env::var("JARVIS_SEARCH_TRACE").is_ok() {
                    let keys: Vec<String> = sc.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
                    let top: Vec<String> = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
                    eprintln!("{:>6} ms {top:?} {keys:?} {}", started.elapsed().as_millis(), sc["outputTranscription"]["text"].as_str().unwrap_or(""));
                }
                // The answer is spoken at speaking pace, and the grounding sources come
                // with generationComplete; turnComplete only follows much later.
                // (A generationComplete before any words was the search step; keep going.)
                if sc["turnComplete"] == true {
                    break;
                }
                if sc["generationComplete"] == true && !answer.trim().is_empty() && grace.is_none() {
                    grace = Some(tokio::time::Instant::now() + Duration::from_millis(1500));
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        let res = tokio::time::timeout(TIMEOUT, collect).await;
        let _ = ws.close(None).await;
        match res {
            Err(_) if answer.trim().is_empty() => bail!("ค้นหานานเกินไป ไม่ได้คำตอบ"),
            Err(_) => {}
            Ok(r) => r?,
        }
        let answer = drop_repeated_tail(&tidy(&answer));
        if answer.is_empty() {
            bail!("ค้นหาแล้วไม่ได้คำตอบ");
        }
        tracing::info!(
            "web_search via {} in {} ms: {} sources",
            self.model,
            started.elapsed().as_millis(),
            sources.len()
        );
        Ok(json!({
            "ok": true,
            "query": query,
            "answer": answer,
            "grounded": !sources.is_empty(),
            "sources": sources.iter().map(|(title, url)| json!({"title": title, "url": url})).collect::<Vec<_>>(),
            "searched_for": queries,
            "note": if sources.is_empty() {
                "ไม่มีแหล่งอ้างอิงแนบมา: ให้บอกผู้ใช้ว่าเป็นข้อมูลจากการค้นที่ยังไม่ได้ยืนยันแหล่ง"
            } else {
                "สรุปจากผลค้นหา Google; แหล่งอ้างอิงแสดงบนหน้าจอ"
            },
            "searched_with": self.model,
        }))
    }
}

/// Web sources and search queries from a `groundingMetadata` block (deduplicated).
pub fn collect_grounding(g: &Value, sources: &mut Vec<(String, String)>, queries: &mut Vec<String>) {
    for c in g["groundingChunks"].as_array().into_iter().flatten() {
        let w = &c["web"];
        let (Some(uri), title) = (w["uri"].as_str(), w["title"].as_str().unwrap_or("")) else { continue };
        if sources.len() < MAX_SOURCES && !sources.iter().any(|s| s.1 == uri) {
            sources.push((title.to_string(), uri.to_string()));
        }
    }
    for q in g["webSearchQueries"].as_array().into_iter().flatten().filter_map(|q| q.as_str()) {
        if !queries.iter().any(|x| x == q) {
            queries.push(q.to_string());
        }
    }
}

/// Transcripts of Thai speech come with stray spaces between syllables; collapse runs.
fn tidy(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The transcription sometimes repeats its last sentence ("…มีผลดังนี้ A ชนะ B มีผลดังนี้ A ชนะ B").
/// Drop a tail of 20+ characters that already appeared just before it.
fn drop_repeated_tail(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    for k in (20..=n / 2).rev() {
        let tail: String = chars[n - k..].iter().collect();
        let head: String = chars[..n - k].iter().collect();
        if head.trim_end().ends_with(tail.trim()) {
            return head.trim_end().to_string();
        }
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grounding_sources_are_collected_once() {
        let g = json!({
            "groundingChunks": [
                {"web": {"uri": "https://a", "title": "bbc.com"}},
                {"web": {"uri": "https://a", "title": "bbc.com"}},
                {"web": {"uri": "https://b", "title": "thairath.co.th"}},
                {"retrievedContext": {}}
            ],
            "webSearchQueries": ["ผลบอล", "ผลบอล"]
        });
        let (mut s, mut q) = (Vec::new(), Vec::new());
        collect_grounding(&g, &mut s, &mut q);
        collect_grounding(&Value::Null, &mut s, &mut q);
        assert_eq!(s, vec![("bbc.com".into(), "https://a".into()), ("thairath.co.th".into(), "https://b".into())]);
        assert_eq!(q, vec!["ผลบอล"]);
        assert_eq!(tidy("  ผล   บอล \n วันนี้ "), "ผล บอล วันนี้");
        let dup = "การแข่งขันเมื่อคืน มีผลดังนี้ ลิเวอร์พูล ชนะ บอร์นมัธ 4-2 มีผลดังนี้ ลิเวอร์พูล ชนะ บอร์นมัธ 4-2";
        assert_eq!(drop_repeated_tail(dup), "การแข่งขันเมื่อคืน มีผลดังนี้ ลิเวอร์พูล ชนะ บอร์นมัธ 4-2");
        let ok = "ราคาหุ้น PTT ปิดที่ 37.30 บาท ราคาสูงสุด 37.80 บาท";
        assert_eq!(drop_repeated_tail(ok), ok);
    }

    #[test]
    fn setup_uses_search_and_transcription() {
        let s = WebSearch::new("k", "").setup();
        assert_eq!(s.model, format!("models/{DEFAULT_SEARCH_MODEL}"));
        assert!(s.tools[0].google_search.is_some());
        assert!(s.output_audio_transcription.is_some());
        assert!(s.realtime_input_config.is_none());
    }

    /// `cargo test -p jarvis-desktop live_web_search -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_web_search() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let cfg = crate::config_store::load_config();
        let key = crate::config_store::load_secrets(&cfg).gemini_api_key;
        let ws = WebSearch::new(&key, "");
        for q in ["ราคาหุ้น PTT วันนี้", "ผลฟุตบอลพรีเมียร์ลีกล่าสุด"] {
            let t = std::time::Instant::now();
            match ws.search(q).await {
                Ok(v) => {
                    println!("{q} ({} ms) -> {v}", t.elapsed().as_millis());
                    if let Ok(dir) = std::env::var("JARVIS_DUMP_DIR") {
                        std::fs::write(format!("{dir}/search.json"), v.to_string()).unwrap();
                    }
                }
                Err(e) => println!("{q} ({} ms) -> ERROR {e:#}", t.elapsed().as_millis()),
            }
        }
    }
}
