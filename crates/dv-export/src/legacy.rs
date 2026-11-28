//! Parser for the legacy XML danmaku format served by `x/v1/dm/list.so`.
//!
//! ```xml
//! <i>
//!   <chatserver>chat.bilibili.com</chatserver>
//!   <maxlimit>1500</maxlimit>
//!   <d p="29.35200,1,25,16777215,1565103107,0,f7a4e1a1,1565103107899,7">text</d>
//! </i>
//! ```
//!
//! This endpoint is capped, but it can still expose danmaku that the protobuf
//! segment endpoint omits, so the sync engine merges both sources keyed by dmid.
//!
//! The scanner is deliberately hand-written: `<d>` content may contain commas,
//! quotes and entities, and a full XML tree buys nothing here.

use dv_core::{Danmaku, Dmid, Result, VaultError};

use crate::xml::unescape;

/// Parse every `<d p="...">...</d>` entry. Entries that cannot be parsed are
/// skipped rather than failing the whole document.
pub fn parse(xml: &[u8]) -> Result<Vec<Danmaku>> {
    let text = std::str::from_utf8(xml)
        .map_err(|e| VaultError::Parse(format!("legacy XML is not UTF-8: {e}")))?;

    if !text.contains("<d ") {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    let mut cursor = 0usize;

    while let Some(open) = text[cursor..].find("<d ") {
        let start = cursor + open;
        let Some(attr_start) = text[start..].find("p=\"") else {
            break;
        };
        let value_start = start + attr_start + 3;
        let Some(quote) = text[value_start..].find('"') else {
            break;
        };
        let value_end = value_start + quote;
        let attr = &text[value_start..value_end];

        // `<d .../>` self-closing form (no content)
        let after_attr = value_end + 1;
        let tag_end = match text[after_attr..].find('>') {
            Some(i) => after_attr + i,
            None => break,
        };
        let self_closing = text[..tag_end].ends_with('/');

        let (content, next) = if self_closing {
            (String::new(), tag_end + 1)
        } else {
            let body_start = tag_end + 1;
            match text[body_start..].find("</d>") {
                Some(i) => {
                    let body_end = body_start + i;
                    (unescape(&text[body_start..body_end]), body_end + 4)
                }
                None => break,
            }
        };

        if let Some(item) = parse_entry(attr, &content) {
            out.push(item);
        }
        cursor = next;
    }

    Ok(out)
}

fn parse_entry(attr: &str, content: &str) -> Option<Danmaku> {
    let fields: Vec<&str> = attr.split(',').collect();
    if fields.len() < 8 {
        return None;
    }

    let progress_ms = (fields[0].trim().parse::<f64>().ok()? * 1000.0).round() as i64;
    let mode = fields[1].trim().parse::<i32>().ok()?;
    let fontsize = fields[2].trim().parse::<i32>().ok()?;
    let color = fields[3].trim().parse::<u32>().ok()?;
    let ctime = fields[4].trim().parse::<i64>().ok()?;
    let pool = fields[5].trim().parse::<i32>().ok()?;
    let mid_hash = fields[6].trim().to_string();
    let dmid = fields[7].trim().parse::<u64>().ok()?;
    let weight = fields
        .get(8)
        .and_then(|w| w.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let extras = if fields.len() > 9 {
        Some(fields[9..].join(","))
    } else {
        None
    };

    Some(Danmaku {
        dmid: Dmid(dmid),
        progress_ms: progress_ms.max(0),
        mode: mode.clamp(0, u8::MAX as i32) as u8,
        fontsize: fontsize.clamp(0, u8::MAX as i32) as u8,
        color: color & 0x00FF_FFFF,
        mid_hash,
        content: content.to_string(),
        ctime,
        weight,
        pool: pool.clamp(0, u8::MAX as i32) as u8,
        attr: 0,
        extras,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Verbatim shape of a real `list.so` payload, including the 9th weight field.
    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?><i><chatserver>chat.bilibili.com</chatserver><chatid>11426350</chatid><mission>0</mission><maxlimit>1500</maxlimit><state>0</state><real_name>0</real_name><source>k-v</source><d p="454.60100,1,25,0,1496635939,0,70fa1bf0,3432621379,10">early</d><d p="13.99200,1,25,16777215,1482930566,0,5911b71d,2790248345,5">a &amp; b &lt;c&gt;</d></i>"#;

    #[test]
    fn parses_entries_and_entities() {
        let items = parse(SAMPLE.as_bytes()).unwrap();
        assert_eq!(items.len(), 2);

        assert_eq!(items[0].dmid.get(), 3_432_621_379);
        assert_eq!(items[0].progress_ms, 454_601);
        assert_eq!(items[0].weight, 10);
        assert_eq!(items[0].content, "early");

        assert_eq!(items[1].dmid.get(), 2_790_248_345);
        assert_eq!(items[1].progress_ms, 13_992);
        assert_eq!(items[1].color, 16_777_215);
        assert_eq!(items[1].content, "a & b <c>");
        assert_eq!(items[1].mid_hash, "5911b71d");
    }

    #[test]
    fn accepts_legacy_eight_field_form() {
        let xml = r#"<i><d p="1.00000,1,25,16777215,1600000000,0,abc,123">x</d></i>"#;
        let items = parse(xml.as_bytes()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].weight, 0);
        assert_eq!(items[0].progress_ms, 1000);
    }

    #[test]
    fn keeps_tail_fields_as_extras() {
        let xml = r#"<i><d p="1.00000,1,25,16777215,1600000000,0,abc,123,7,9,zz">x</d></i>"#;
        let items = parse(xml.as_bytes()).unwrap();
        assert_eq!(items[0].weight, 7);
        assert_eq!(items[0].extras.as_deref(), Some("9,zz"));
    }

    #[test]
    fn skips_malformed_entries() {
        let xml = r#"<i><d p="oops">bad</d><d p="1.00000,1,25,16777215,1600000000,0,abc,42">good</d></i>"#;
        let items = parse(xml.as_bytes()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].dmid.get(), 42);
    }

    #[test]
    fn empty_document_is_fine() {
        assert!(
            parse(br#"<?xml version="1.0"?><i><maxlimit>1500</maxlimit></i>"#)
                .unwrap()
                .is_empty()
        );
        assert!(parse(b"").unwrap().is_empty());
    }

    #[test]
    fn handles_self_closing_and_unicode() {
        let xml = r#"<i><d p="1.00000,1,25,16777215,1600000000,0,abc,7"/><d p="2.00000,1,25,16777215,1600000000,0,abc,8">前方高能</d></i>"#;
        let items = parse(xml.as_bytes()).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].content, "");
        assert_eq!(items[1].content, "前方高能");
    }
}
