# J.A.R.V.I.S. — ผู้ช่วยเสียงคุมบ้าน (Rust + Gemini Live)

เป้าหมายหลัก: สั่ง Home Assistant ได้ฉลาดกว่า Google Nest Mini

## โครงสร้าง
| crate | หน้าที่ |
|---|---|
| `crates/gemini-live` | type ของโปรโตคอล Gemini Live (serde อย่างเดียว ใช้ซ้ำบน ESP32 ได้) |
| `crates/jarvis-core` | config, persona prompt, นโยบายความปลอดภัย HA, ข้อมูลบ้านแบบย่อ |
| `crates/jarvis-desktop` | แอป GUI (egui) + backend (tokio): Gemini session, เครื่องมือ HA, ระบบเสียง (ไมค์/ลำโพง/AEC/NS) |

## รัน
```powershell
cargo run -p jarvis-desktop
```
เปิดครั้งแรกจะมี wizard ให้ใส่ Gemini API key และ Home Assistant URL/Token
ค่าทั้งหมดแก้ภายหลังได้ที่แท็บ **ตั้งค่า**

- ค่าตั้งปกติ: `%APPDATA%\Jarvis\config\config.toml` (ถ้าตั้ง `JARVIS_CONFIG_DIR` จะใช้โฟลเดอร์นั้นแทน)
- API key/Token: Windows Credential Manager (service `jarvis-assistant`)
- ไฟล์ทดสอบเสียง: `%LOCALAPPDATA%\Jarvis\data\audio-test\raw.wav`, `clean.wav`

## ทดสอบ
```powershell
cargo test --workspace
```
สำหรับการคุมบ้าน ให้ทดสอบตาม [tests/ha_scenarios.md](tests/ha_scenarios.md)

## สถานะ
- [x] M1: GUI + ตั้งค่า + สั่ง HA ด้วยการพิมพ์ + Jarvis ตอบเป็นเสียง
- [x] M1.5: ไมค์ + AEC/NS/AGC (`sonora` = WebRTC APM แบบ Rust ล้วน) + แท็บเสียง + audio-test
- [x] M2: คุยด้วยเสียงสด (ปุ่มเริ่มฟัง / กดค้างเพื่อพูด / hotkey `Ctrl+Alt+J`, พูดแทรกได้, หยุดฟังเองเมื่อเงียบ)
- [x] M3: ยืนยันก่อนสั่ง lock/alarm ต้องมีคำตอบจากผู้ใช้จริง, เครื่องมือคอมพิวเตอร์ (ปรับเสียง, คุมเพลง, เปิดแอปในรายการ, ข้อมูลเครื่อง)
- [x] M4: MCP (stdio + Streamable HTTP, เลือก tool ได้, นำเข้า JSON แบบ Claude Desktop, ปุ่มเพิ่ม MCP ของ Home Assistant)
- [x] M5: คำปลุก "Hey Jarvis" (openWakeWord ในเครื่อง, เลือกคำ/ความไวได้, เสียงติ๊ง, เรียกชื่อระหว่างผู้ช่วยพูด = หยุดพูด)
- [ ] M6: ทำให้แข็งแรงขึ้น
