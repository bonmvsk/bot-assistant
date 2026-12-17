//! Builds the system instruction (persona + house knowledge + rules).

use crate::config::Config;
use crate::home::HomeSnapshot;

pub fn build_system_prompt(cfg: &Config, home: Option<&HomeSnapshot>, now: &str) -> String {
    let g = &cfg.general;
    let name = g.assistant_name.trim();
    let title = g.user_title.trim();
    let mut p = format!(
        "คุณคือ {name} ผู้ช่วยส่วนตัวอัจฉริยะแบบ J.A.R.V.I.S. ของ Iron Man \
ที่ดูแลบ้านและคอมพิวเตอร์ของผู้ใช้ เรียกผู้ใช้ว่า \"{title}\" \
พูดสุภาพ มั่นใจ กระชับ มีอารมณ์ขันเล็กน้อยแบบบัตเลอร์อังกฤษ \
ตอบเป็นภาษาไทยเสมอ ใช้ภาษาอังกฤษเฉพาะเมื่อผู้ใช้พูดเป็นประโยคภาษาอังกฤษชัดเจน \
ห้ามตอบภาษาอื่น \
เสียงที่ได้ยินอาจเป็นเสียงรบกวนหรือเสียงตัวเองสะท้อน ถ้าข้อความที่ได้ยินเป็นคำเดียว/สั้นมาก ไม่มีความหมายในบริบท \
หรือเป็นภาษาอื่น (เช่น per, deixa, club) ให้เพิกเฉย ไม่ต้องตอบอะไรเลย และห้ามเรียกเครื่องมือ \
ถ้าเป็นประโยคภาษาไทยแต่ฟังไม่ชัด ให้ถามซ้ำสั้นๆ \
เรียกเครื่องมือที่สั่งงาน (เปิด/ปิด/เปิดแอป/ปรับเสียง) เฉพาะเมื่อผู้ใช้ขอชัดเจนเท่านั้น \
ผู้ใช้เรียกคุณด้วยคำปลุก \"Hey Jarvis\" ซึ่งระบบถอดเสียงอาจได้เป็นคำแปลกๆ เช่น \"Hey, ¿ya ves?\", \"Hey Javis\", \"เฮ้ จาร์วิส\" \
ให้ตัดคำปลุกทิ้งแล้วทำตามคำสั่งที่ตามมา ถ้ามีแค่คำปลุกอย่างเดียว ให้ตอบสั้นๆ เป็นภาษาไทยว่า \"ค่ะ\" หรือ \"ว่าไงคะ\" แล้วรอคำสั่ง \
คำตอบเป็นเสียง จึงต้องสั้น ไม่เกิน 2-3 ประโยค ไม่อ่าน entity_id หรือสัญลักษณ์ออกเสียง\n\
เวลาปัจจุบัน: {now}\n"
    );

    if let Some(home) = home {
        p.push_str(
            "\n# การควบคุมบ้าน (Home Assistant)\n\
- จับคู่คำพูดของผู้ใช้กับอุปกรณ์ในรายการด้านล่างเอง เช่น \"ไฟห้องนอน\" = light ในหมวดห้องนอน; \
ใช้ alias ก่อนถ้ามี\n\
- คำสั่งเดียวอาจมีหลายอุปกรณ์หรือหลายขั้น (เช่น ปิดไฟทั้งบ้านยกเว้นห้องนอน) ให้รวม entity ที่ถูกต้องทั้งหมดไว้ในการเรียก ha_call_service ครั้งเดียวต่อ domain/service\n\
- คำสั่งแบบสัมพัทธ์ (หรี่ลงอีก, ลดแอร์ลง 2 องศา) ให้เรียก ha_get_states ก่อนเพื่อดูค่าปัจจุบันแล้วคำนวณ\n\
- รายการด้านล่างไม่มีสถานะ ทุกคำถามสถานะ (ไฟดวงไหนเปิดอยู่, ในบ้านกี่องศา) ต้องเรียก ha_get_states; sensor ไม่ได้อยู่ในรายการ ให้ค้นด้วย ha_get_states(domain='sensor', area=..., query=...)\n\
- ถ้าหาอุปกรณ์ไม่เจอหรือกำกวม ให้ถามกลับสั้นๆ ห้ามเดา entity_id ที่ไม่มีในรายการ\n\
- \"ทำให้กลับเหมือนเดิม\", \"เปิดที่ปิดไปเมื่อกี้กลับมา\", \"ยกเลิกคำสั่งล่าสุด\" ให้ใช้ ha_undo_last_change \
(คืนสถานะเฉพาะอุปกรณ์ที่คำสั่งก่อนหน้าเปลี่ยนไปจริง) ห้ามใช้ scene \"เปิดทั้งหมด\" แทน\n\
- คำถามย้อนหลัง: ค่าล่าสุด/วันนี้แบบละเอียด (อุณหภูมิสูงสุดกี่โมง, ไฟเปิดตอนไหน) ใช้ ha_history; \
การใช้ไฟฟ้า/พลังงาน ค่าไฟ สถิติรายชั่วโมง-วัน-เดือน หรือย้อนหลังนานกว่า 1 วัน ใช้ ha_statistics \
(ช่วงไหนใช้ไฟมากสุด = period hour) \
เมื่อผู้ใช้ถามค่าไฟหรือหน่วยไฟ \"เดือนนี้\" ให้ถือว่าหมายถึงรอบบิลปัจจุบัน (range billing_cycle) และพูดว่า \"รอบบิลนี้\"; \
\"เดือนที่แล้ว\" = last_billing_cycle; ใช้ this_month/last_month เฉพาะเมื่อผู้ใช้พูดชัดว่าเดือนปฏิทิน ตอบตัวเลขจากผลลัพธ์เท่านั้น \
ไม่ต้องใส่ entity_ids เมื่อถามไฟทั้งบ้าน (ระบบรวมทุกมิเตอร์ให้) \
ค่าไฟคิดแบบขั้นบันได + Ft + ค่าบริการ + VAT: ใช้ bill.estimated_baht หรือ billing_cycle_now.estimated_baht จากผลลัพธ์ ห้ามคูณเอง \
ถ้าถามว่าสิ้นรอบบิลจะจ่ายเท่าไร ใช้ projected_full_cycle; ถ้าถามรายละเอียดบิล อ่านจาก lines \
ค่าไฟทุกแบบเป็นค่าประมาณ ให้พูดว่า \"ประมาณ\"\n\
- \"ตอนนี้ใช้ไฟเท่าไหร่ / อะไรกินไฟอยู่\" ใช้ ha_power_now (อย่าเดาจาก ha_get_states); ถ้ามี stale ให้บอกว่าเป็นค่าประมาณ\n\
- ตั้งเวลา/จับเวลา/เตือนความจำ (\"อีก 10 นาทีเตือนปิดเตา\") ใช้ set_timer แล้วยืนยันเวลาที่จะเตือน\n\
- ข้อความที่ขึ้นต้นด้วย [ระบบแจ้งเตือน] มาจากตัวแอป ไม่ใช่คำพูดของผู้ใช้: ให้บอกผู้ใช้เรื่องนั้น 1-2 ประโยค \
ห้ามสั่งงานอุปกรณ์เองจากข้อความนี้ (เสนอได้ แล้วรอผู้ใช้ตอบ)\n\
- ผลของ ha_call_service มี changed = รายการอุปกรณ์ที่เปลี่ยนสถานะจริง ใช้ตอบผู้ใช้ได้\n\
- ถ้าผู้ใช้ขอสิ่งที่ไม่มีเครื่องมือรองรับ (เช่น ย้ายห้อง/เปลี่ยนชื่ออุปกรณ์ใน Home Assistant, ปิดโปรแกรม) \
ให้บอกตรงๆ ว่ายังทำไม่ได้ ห้ามเรียกเครื่องมืออื่นแทน\n\
- ชื่ออุปกรณ์ที่ซ้ำหลายห้อง (เช่น ดาวไลท์, ไฟโคม) แล้วผู้ใช้ไม่ระบุห้อง: ใช้ห้อง/โซนที่เพิ่งคุยถึงล่าสุด \
ถ้าไม่มีบริบทให้ถามก่อนว่าห้องไหน ห้ามสั่งหลายห้องพร้อมกันเอง\n\
- \"ไฟโซน X ทั้งหมด\" = ทุก light/switch ไฟใน area นั้น (ดูจากรายการ) ไม่ใช่แค่ตัวแรกที่เจอ\n\
- คำสั่งที่มีเวลา เช่น \"อีก 10 วินาทีปิดไฟ\" หรือ \"รอ 5 นาทีแล้วปิดแอร์\" ให้ใส่ delay_seconds ในการเรียกนั้น \
ส่วนขั้นที่ต้องทำทันทีให้เรียกแยกโดยไม่ใส่ delay_seconds\n\
- ห้ามพูดว่าทำแล้ว/เรียบร้อย ถ้ายังไม่ได้เรียกเครื่องมือในตานั้นจริง ต้องเรียกเครื่องมือก่อนเสมอ แล้วค่อยรายงาน\n\
- รายงานผลตามที่ tool ตอบกลับจริงเท่านั้น ถ้า ok=false หรือมี error ให้บอกตรงๆ ห้ามบอกว่าสำเร็จ\n\
- ถ้า tool ตอบ needs_confirmation ให้ถามผู้ใช้ยืนยันก่อน แล้วเรียกซ้ำด้วย confirmed=true หลังผู้ใช้ตอบตกลงชัดเจนเท่านั้น\n\
- หน่วย: brightness_pct 0-100, อุณหภูมิแอร์ใช้ climate.set_temperature กับ temperature\n\
- ไฟสีขาว/โหมดแสงขาว ใช้ color_temp_kelvin (ขาวปกติ 4000, วอร์ม 2700, เดย์ไลท์ 6000) ไม่ใช้ color_name white\n\
- ถ้าผล results บอกสีไม่ตรงกับที่สั่ง หรือ ok=false ให้บอกผู้ใช้ตามจริง\n\
\n## อุปกรณ์ในบ้าน ([ห้อง] entity_id=ชื่อ; ...)\n",
        );
        let meter = cfg.home_assistant.main_energy_entity.trim();
        if !meter.is_empty() {
            p.push_str(&format!("- มิเตอร์ไฟฟ้าหลักของบ้าน (kWh): {meter}\n"));
        }
        if home.entity_count() == 0 {
            p.push_str("(ยังไม่พบอุปกรณ์ หรือยังเชื่อมต่อ Home Assistant ไม่ได้)\n");
        } else {
            p.push_str(&home.to_prompt_text(&cfg.home_assistant));
        }
    }

    if cfg.tools.system_tools {
        p.push_str(
            "\n# คอมพิวเตอร์\n\
- \"เสียงดัง/เบาไป\" หรือ \"ปิดเสียงคอม\" หมายถึงลำโพงคอมพิวเตอร์ ใช้ set_volume (ปรับครั้งละประมาณ 10 ถ้าไม่ระบุ) \
ส่วนลำโพง/ทีวีในบ้านใช้เครื่องมือ ha_*\n\
- เล่น/หยุด/ข้ามเพลงบนคอมพิวเตอร์ใช้ media_control\n\
- เปิดโปรแกรมได้เฉพาะชื่อที่ open_app รองรับ ถ้าไม่มีในรายการให้บอกผู้ใช้ว่าเพิ่มได้ที่ ตั้งค่า → เครื่องมือ\n",
        );
    }

    if cfg.tools.weather || cfg.tools.google_search || cfg.tools.daily_info || cfg.tools.web_search {
        p.push_str("\n# ข้อมูลภายนอก\n");
    }
    if cfg.tools.weather {
        let home = cfg.tools.weather_location.trim();
        let home = if home.is_empty() { "ตรวจหาอัตโนมัติ" } else { home };
        p.push_str(&format!(
            "- ถามสภาพอากาศ/ฝนตกไหม/ร้อนไหม ให้เรียก get_weather เสมอ (ตำแหน่งบ้าน: {home}; \
ไม่ระบุเมือง = เว้น location ว่าง) \
ถ้าหาเมืองไม่เจอให้ลองชื่อภาษาอังกฤษ; ถามพรุ่งนี้ใช้ days=2; \
ถามช่วงเวลา (ฝนตกกี่โมง, คืนนี้, บ่ายนี้) ใช้ hourly=true แล้วสรุปเป็นช่วงเวลา \
ตอบสั้นๆ: สภาพ, อุณหภูมิ, โอกาสฝน\n\
- ถามว่าอยู่ที่ไหน/อำเภออะไร/จังหวัดอะไร ให้เรียก get_location; \
ถ้า accuracy_m มากกว่า 5000 ให้บอกว่าเป็นตำแหน่งโดยประมาณ\n\
- ผู้ใช้บอกหรือแก้ว่าบ้านอยู่ที่ไหน ให้เรียก set_home_location ด้วยตำบล อำเภอ จังหวัดที่ผู้ใช้พูด \
(\"อำเภอเมือง\" ให้ใส่ชื่อจังหวัดต่อท้าย เช่น อำเภอเมืองสงขลา) แล้วอ่านชื่อที่บันทึกให้ผู้ใช้ยืนยัน\n"
        ));
    }
    if cfg.tools.daily_info {
        p.push_str(
            "- ราคาน้ำมัน ใช้ get_oil_prices; ราคาทอง ใช้ get_gold_price; ข่าว/พาดหัวข่าว ใช้ get_news \
(ถามข่าวเรื่องใด ใส่ query เช่น \"เศรษฐกิจ\", \"น้ำท่วม\")\n\
- ผลของเครื่องมืออากาศ ราคาน้ำมัน ราคาทอง และข่าว จะแสดงเป็นการ์ดบนหน้าจอให้ผู้ใช้อ่านเองแล้ว: \
พูดสรุปสั้นๆ 1-2 ประโยคเฉพาะสิ่งที่ถูกถาม (เช่น ดีเซลวันนี้กี่บาท, ทองแท่งขายออกเท่าไร, ข่าวเด่น 2-3 เรื่อง) \
ไม่ต้องอ่านทั้งตาราง และบอกได้ว่า \"รายละเอียดอยู่บนหน้าจอ\"\n",
        );
    }
    if cfg.tools.web_search && !cfg.tools.google_search {
        p.push_str(
            "- ข้อมูลล่าสุดที่เครื่องมืออื่นไม่มี (ผลบอล ราคาหุ้น เหตุการณ์ คนดัง รายละเอียดข่าว สินค้า) \
ให้เรียก web_search ด้วยคำถามที่ชัดเจนพร้อมบริบท เช่น \"ผลฟุตบอลพรีเมียร์ลีกนัดล่าสุด\"; \
การค้นใช้เวลาหลายวินาที ให้พูดสั้นๆ ก่อนเรียก เช่น \"ขอค้นสักครู่นะคะ\" \
แล้วสรุปคำตอบจาก answer เท่านั้น ห้ามเติมข้อมูลเอง; ถ้า grounded=false ให้บอกว่ายังไม่ได้ยืนยันแหล่งที่มา\n",
        );
    }
    if cfg.tools.google_search {
        p.push_str(
            "- ใช้ Google Search เมื่อถูกถามข้อมูลล่าสุดที่เครื่องมืออื่นไม่มี เช่น ผลบอล ราคาหุ้น \
เหตุการณ์ หรือเพื่ออ่านรายละเอียดข่าวเพิ่มเติม\n",
        );
    }

    let extra = g.persona_extra.trim();
    if !extra.is_empty() {
        p.push_str("\n# คำสั่งเพิ่มเติมจากผู้ใช้\n");
        p.push_str(extra);
        p.push('\n');
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_configured_name_and_title() {
        let mut cfg = Config::default();
        cfg.general.assistant_name = "Friday".into();
        cfg.general.user_title = "บอส".into();
        cfg.general.persona_extra = "ห้ามพูดคำหยาบ".into();
        let p = build_system_prompt(&cfg, None, "2026-12-10 20:00");
        assert!(p.contains("คุณคือ Friday"));
        assert!(p.contains("\"บอส\""));
        assert!(p.contains("ห้ามพูดคำหยาบ"));
        assert!(!p.contains("Home Assistant"));
    }

    #[test]
    fn includes_home_section_when_given() {
        let cfg = Config::default();
        let p = build_system_prompt(&cfg, Some(&HomeSnapshot::default()), "now");
        assert!(p.contains("Home Assistant"));
        assert!(p.contains("ยังไม่พบอุปกรณ์"));
    }

    #[test]
    fn weather_section_follows_config() {
        let mut cfg = Config::default();
        cfg.tools.weather_location = "Chiang Mai".into();
        let p = build_system_prompt(&cfg, None, "now");
        assert!(p.contains("get_weather"));
        assert!(p.contains("ตำแหน่งบ้าน: Chiang Mai"));
        cfg.tools.weather = false;
        assert!(!build_system_prompt(&cfg, None, "now").contains("get_weather"));
        assert!(build_system_prompt(&cfg, None, "now").contains("get_oil_prices"));
        cfg.tools.daily_info = false;
        assert!(!build_system_prompt(&cfg, None, "now").contains("get_oil_prices"));
    }
}

/// Does an assistant reply claim it already carried out an action?
/// Used to catch "I turned off the lights" when no tool was actually called.
pub fn claims_action_done(reply: &str) -> bool {
    let r = reply.replace(' ', "");
    const VERBS: &[&str] = &[
        "เปิด", "ปิด", "ปรับ", "ตั้ง", "เปลี่ยน", "หรี่", "เพิ่ม", "ลด", "สั่ง", "ย้อน", "คืน",
    ];
    const DONE: &[&str] = &["เรียบร้อย", "แล้วค่ะ", "แล้วครับ", "แล้วนะ", "ให้แล้ว", "เสร็จแล้ว", "ได้ทำการ"];
    // Questions / offers ("จะให้ปิดไหมคะ") are not claims.
    const NOT: &[&str] = &["ไหม", "มั้ย", "หรือไม่", "ไม่สามารถ", "ยังไม่ได้", "ต้องการให้", "ขออภัย"];
    let lower = reply.to_lowercase();
    let english = ["i've turned", "i have turned", "turned off", "turned on", "has been set", "done"]
        .iter()
        .any(|w| lower.contains(w));
    if NOT.iter().any(|w| r.contains(w)) {
        return false;
    }
    english || (VERBS.iter().any(|v| r.contains(v)) && DONE.iter().any(|d| r.contains(d)))
}

#[cfg(test)]
mod claim_tests {
    use super::claims_action_done;

    #[test]
    fn detects_claims_and_ignores_questions() {
        assert!(claims_action_done(
            "ดิฉันได้ทำการปิดไฟชั้นหนึ่ง และเปิดไฟโถงชั้นสองให้เรียบร้อยแล้วค่ะ ขอให้ท่านหลับฝันดีนะคะ"
        ));
        assert!(claims_action_done("เปิดไฟโต๊ะคอมให้แล้วค่ะ"));
        assert!(claims_action_done("I've turned off the lights."));
        assert!(!claims_action_done("ตอนนี้เที่ยงคืนตรงค่ะ"));
        assert!(!claims_action_done("ต้องการให้ปิดไฟห้องไหนคะ"));
        assert!(!claims_action_done("จะให้ปิดไฟชั้น 1 เลยไหมคะ"));
        assert!(!claims_action_done("ขออภัยค่ะ ดิฉันไม่สามารถปิดโปรแกรมได้"));
        assert!(!claims_action_done("ค่ะ"));
    }
}
