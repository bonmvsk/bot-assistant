//! Everyday Thai information: fuel prices (Bangchak), gold prices (Gold Traders
//! Association) and news headlines (Google News RSS). Free sources, no API key, and
//! none of it uses the voice model's quota.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::time::Duration;

const OIL_URL: &str = "https://oil-price.bangchak.co.th/ApiOilPrice2/th";
const GOLD_URL: &str = "https://www.goldtraders.or.th/";
const NEWS_URL: &str = "https://news.google.com/rss";
const NEWS_SEARCH_URL: &str = "https://news.google.com/rss/search";
const MAX_NEWS: usize = 8;

#[derive(Clone)]
pub struct InfoClient {
    http: reqwest::Client,
}

impl InfoClient {
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) jarvis-desktop")
            .build()?;
        Ok(Self { http })
    }

    async fn text(&self, url: &str, query: &[(&str, &str)], what: &str) -> Result<String> {
        let resp = self
            .http
            .get(url)
            .query(query)
            .send()
            .await
            .with_context(|| format!("เชื่อมต่อแหล่ง{what}ไม่ได้"))?;
        if !resp.status().is_success() {
            bail!("แหล่ง{what}ตอบ HTTP {}", resp.status());
        }
        Ok(resp.text().await?)
    }

    pub async fn oil_prices(&self) -> Result<Value> {
        let body = self.text(OIL_URL, &[], "ราคาน้ำมัน").await?;
        let v: Value = serde_json::from_str(&body).context("ข้อมูลราคาน้ำมันอ่านไม่ได้")?;
        parse_oil(&v).context("รูปแบบข้อมูลราคาน้ำมันเปลี่ยนไป")
    }

    pub async fn gold_price(&self) -> Result<Value> {
        let html = self.text(GOLD_URL, &[], "ราคาทอง").await?;
        parse_gold(&html).context("อ่านราคาทองจากเว็บสมาคมค้าทองคำไม่ได้ (หน้าเว็บอาจเปลี่ยน)")
    }

    /// Top headlines, or headlines matching `query`.
    pub async fn news(&self, query: &str, limit: usize) -> Result<Value> {
        let base = [("hl", "th"), ("gl", "TH"), ("ceid", "TH:th")];
        let q = query.trim();
        let xml = if q.is_empty() {
            self.text(NEWS_URL, &base, "ข่าว").await?
        } else {
            let mut p = base.to_vec();
            p.push(("q", q));
            self.text(NEWS_SEARCH_URL, &p, "ข่าว").await?
        };
        let items = parse_rss(&xml, limit.clamp(1, MAX_NEWS));
        Ok(json!({
            "ok": true,
            "query": q,
            "items": items,
            "source": "Google News",
        }))
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Bangchak's answer: one object whose `OilList` is a JSON string of fuels.
pub fn parse_oil(v: &Value) -> Option<Value> {
    let o = v.as_array().and_then(|a| a.first()).unwrap_or(v);
    let list: Value = match &o["OilList"] {
        Value::String(s) => serde_json::from_str(s).ok()?,
        other => other.clone(),
    };
    let prices: Vec<Value> = list
        .as_array()?
        .iter()
        .filter_map(|f| {
            let today = num(&f["PriceToday"])?;
            let tomorrow = num(&f["PriceTomorrow"]).unwrap_or(today);
            let yesterday = num(&f["PriceYesterday"]).unwrap_or(today);
            Some(json!({
                "name": f["OilName"].as_str()?.trim(),
                "today": today,
                "tomorrow": tomorrow,
                "change_tomorrow": ((tomorrow - today) * 100.0).round() / 100.0,
                "change_since_last": ((today - yesterday) * 100.0).round() / 100.0,
            }))
        })
        .collect();
    if prices.is_empty() {
        return None;
    }
    Some(json!({
        "ok": true,
        "station": "บางจาก",
        "prices_baht_per_litre": prices,
        "effective": o["OilRemark2"].as_str().unwrap_or("").trim(),
        "note": o["OilRemark"].as_str().unwrap_or("").trim(),
        "source": "บางจาก (ราคาขายปลีก กทม.)",
    }))
}

/// Visible text of an HTML page as `|`-separated pieces.
fn html_pieces(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_tag = false;
    let mut skip_until: Option<&str> = None;
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if let Some(end) = skip_until {
            match lower[i..].find(end) {
                Some(p) => {
                    i += p + end.len();
                    skip_until = None;
                }
                None => break,
            }
            continue;
        }
        let c = bytes[i];
        if c == b'<' {
            if lower[i..].starts_with("<script") {
                skip_until = Some("</script>");
                continue;
            }
            if lower[i..].starts_with("<style") {
                skip_until = Some("</style>");
                continue;
            }
            in_tag = true;
            let t = cur.trim();
            if !t.is_empty() {
                out.push(unescape(t));
            }
            cur.clear();
        } else if c == b'>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            // Push whole UTF-8 characters.
            let ch_len = utf8_len(c);
            cur.push_str(&html[i..i + ch_len]);
            i += ch_len;
            continue;
        }
        i += 1;
    }
    out
}

fn utf8_len(first: u8) -> usize {
    match first {
        b if b < 0x80 => 1,
        b if b >= 0xF0 => 4,
        b if b >= 0xE0 => 3,
        _ => 2,
    }
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn money(s: &str) -> Option<f64> {
    let t: String = s.chars().filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+').collect();
    if t.is_empty() || !s.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    t.trim_start_matches('+').parse().ok()
}

/// Gold Traders Association front page: the block after "ประจำวันที่ … เวลา … (ครั้งที่ N)".
pub fn parse_gold(html: &str) -> Option<Value> {
    let p = html_pieces(html);
    let start = p.iter().position(|s| s.contains("ประจำวันที่"))?;
    let stamp = p[start].clone();
    let rest = &p[start + 1..];
    // The number right after a label, searching from `from`.
    let after = |label: &str, from: usize| -> Option<(f64, usize)> {
        let i = rest.iter().skip(from).position(|s| s.contains(label))? + from;
        rest.iter().enumerate().skip(i + 1).take(4).find_map(|(j, s)| money(s).map(|v| (v, j)))
    };
    let bar = rest.iter().position(|s| s.contains("ทองคำแท่ง"))?;
    let (bar_buy, i1) = after("รับซื้อ", bar)?;
    let (bar_sell, i2) = after("ขายออก", i1)?;
    let orn = rest.iter().skip(i2).position(|s| s.contains("ทองรูปพรรณ"))? + i2;
    let (orn_base, i3) = after("ฐานภาษี", orn)?;
    let (orn_sell, i4) = after("ขายออก", i3)?;
    let since_last = after("ประกาศก่อนหน้า", i4).map(|v| v.0);
    let since_yesterday = after("วันก่อนหน้า", i4).map(|v| v.0);
    // "ประจำวันที่ 17/12/2569 เวลา 16:26 (ครั้งที่ 16)"
    let round = stamp
        .split("ครั้งที่")
        .nth(1)
        .and_then(|s| s.chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse::<u32>().ok());
    Some(json!({
        "ok": true,
        "announced": stamp.trim(),
        "round_today": round,
        "purity": "96.5%",
        "unit": "บาทต่อน้ำหนัก 1 บาททอง",
        "bar": {"buy": bar_buy, "sell": bar_sell},
        "ornament": {"tax_base_buy": orn_base, "sell": orn_sell},
        "change_since_last_announcement": since_last,
        "change_since_yesterday": since_yesterday,
        "source": "สมาคมค้าทองคำ",
    }))
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let a = s.find(&open)?;
    let body = a + s[a..].find('>')? + 1;
    let end = body + s[body..].find(&close)?;
    Some(&s[body..end])
}

/// Headlines from an RSS feed: title (without the " - Source" tail), source, time, link.
pub fn parse_rss(xml: &str, limit: usize) -> Vec<Value> {
    let mut out = Vec::new();
    for chunk in xml.split("<item>").skip(1) {
        if out.len() >= limit {
            break;
        }
        let item = chunk.split("</item>").next().unwrap_or(chunk);
        let Some(raw_title) = tag(item, "title") else { continue };
        let title = unescape(raw_title.trim_start_matches("<![CDATA[").trim_end_matches("]]>"));
        let source = tag(item, "source").map(unescape).unwrap_or_default();
        let headline = match title.rsplit_once(" - ") {
            Some((h, s)) if !source.is_empty() && s.trim() == source.trim() => h.trim().to_string(),
            _ => title.trim().to_string(),
        };
        let published = tag(item, "pubDate")
            .and_then(|d| chrono::DateTime::parse_from_rfc2822(d.trim()).ok())
            .map(|d| d.with_timezone(&chrono::Local).format("%d/%m %H:%M").to_string())
            .unwrap_or_default();
        out.push(json!({
            "title": headline,
            "source": source,
            "published": published,
            "link": tag(item, "link").map(unescape).unwrap_or_default(),
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bangchak_oil_list() {
        let v = json!([{
            "OilRemark2": "ราคามีผล ณ วันที่ 12 ธ.ค. 69 เวลา 05.00 น.",
            "OilRemark": "หมายเหตุ: ราคาขายปลีก กทม.",
            "OilList": "[{\"OilName\":\"ดีเซล B20\",\"PriceYesterday\":32.90,\"PriceToday\":32.20,\"PriceTomorrow\":32.50},{\"OilName\":\"แก๊สโซฮอล์ 95 S EVO\",\"PriceYesterday\":38.19,\"PriceToday\":38.19,\"PriceTomorrow\":38.19}]"
        }]);
        let o = parse_oil(&v).unwrap();
        let p = &o["prices_baht_per_litre"];
        assert_eq!(p[0]["name"], "ดีเซล B20");
        assert_eq!(p[0]["today"], 32.2);
        assert_eq!(p[0]["change_tomorrow"], 0.3);
        assert_eq!(p[0]["change_since_last"], -0.7);
        assert_eq!(p[1]["change_tomorrow"], 0.0);
        assert!(o["effective"].as_str().unwrap().contains("12 ธ.ค."));
        assert!(parse_oil(&json!([{"OilList": "[]"}])).is_none());
    }

    #[test]
    fn parses_gold_traders_block() {
        let html = r#"<html><head><style>.x{}</style><script>var a="ประจำวันที่";</script></head><body>
            <h1>ราคาทองตามประกาศ<span>สมาคมค้าทองคำ</span></h1>
            <div><span>ทองคำแท่ง</span><span>รับซื้อ</span><span>1.00</span></div>
            <p>ประจำวันที่ 17/12/2569 เวลา 16:26 (ครั้งที่ 16)</p>
            <div><span>ทองคำแท่ง</span><span>96.5%</span></div>
            <div><span>รับซื้อ</span><span>59,200.00</span></div>
            <div><span>ขายออก</span><span>59,400.00</span></div>
            <div><span>ทองรูปพรรณ</span><span>96.5%</span></div>
            <div><span>ฐานภาษี</span><span>58,017.32</span></div>
            <div><span>ขายออก</span><span>60,200.00</span></div>
            <div><span>เทียบกับประกาศก่อนหน้า</span><span>+50.00</span></div>
            <div><span>เทียบกับวันก่อนหน้า</span><span>-300.00</span></div>
        </body></html>"#;
        let g = parse_gold(html).unwrap();
        assert_eq!(g["bar"]["buy"], 59200.0);
        assert_eq!(g["bar"]["sell"], 59400.0);
        assert_eq!(g["ornament"]["tax_base_buy"], 58017.32);
        assert_eq!(g["ornament"]["sell"], 60200.0);
        assert_eq!(g["change_since_last_announcement"], 50.0);
        assert_eq!(g["change_since_yesterday"], -300.0);
        assert_eq!(g["round_today"], 16);
        assert!(parse_gold("<html>nothing</html>").is_none());
    }

    #[test]
    fn parses_google_news_rss() {
        let xml = r#"<rss><channel><title>Google News</title>
            <item><title>กรมอุตุฯ เตือน อากาศเย็น 20-24 ธ.ค. - ช่อง 7</title><link>https://news.google.com/a?x=1&amp;y=2</link>
            <pubDate>Thu, 17 Dec 2026 08:13:32 GMT</pubDate><source url="https://ch7.com">ช่อง 7</source></item>
            <item><title>ข่าวที่สอง &amp; อื่นๆ - BBC</title><link>https://b</link><pubDate>bad</pubDate><source url="x">BBC</source></item>
            <item><title>ข่าวที่สาม</title><link>https://c</link></item>
        </channel></rss>"#;
        let items = parse_rss(xml, 2);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["title"], "กรมอุตุฯ เตือน อากาศเย็น 20-24 ธ.ค.");
        assert_eq!(items[0]["source"], "ช่อง 7");
        assert_eq!(items[0]["link"], "https://news.google.com/a?x=1&y=2");
        assert!(!items[0]["published"].as_str().unwrap().is_empty());
        assert_eq!(items[1]["title"], "ข่าวที่สอง & อื่นๆ");
        assert_eq!(items[1]["published"], "");
    }

    /// `cargo test -p jarvis-desktop live_info -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_info_sources() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let c = InfoClient::new().unwrap();
        println!("OIL  {}", c.oil_prices().await.unwrap());
        println!("GOLD {}", c.gold_price().await.unwrap());
        let n = c.news("", 3).await.unwrap();
        println!("NEWS {n}");
        assert_eq!(n["items"].as_array().unwrap().len(), 3);
        let q = c.news("ราคาทอง", 2).await.unwrap();
        println!("NEWS q {q}");
        // JARVIS_DUMP_DIR=… saves the answers for the UI preview.
        if let Ok(dir) = std::env::var("JARVIS_DUMP_DIR") {
            let w = crate::tools::weather::WeatherClient::new().unwrap();
            let place = w.place("Bangkok").await.unwrap();
            let weather = w.weather_at(&place, 5, true).await.unwrap();
            for (name, v) in [
                ("oil", c.oil_prices().await.unwrap()),
                ("gold", c.gold_price().await.unwrap()),
                ("news", c.news("", 5).await.unwrap()),
                ("weather", weather),
            ] {
                std::fs::write(format!("{dir}/{name}.json"), v.to_string()).unwrap();
            }
        }
    }
}
