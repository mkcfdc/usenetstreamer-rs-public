//! Parse Newznab XML responses and errors.

use serde_json::Value;

pub(super) fn attr_value(tag: &str, name: &str) -> Option<String> {
    let key = format!("{}=", name);
    let idx = tag.to_ascii_lowercase().find(&key)?;
    let rest = tag[idx + key.len()..].trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let body = &rest[quote.len_utf8()..];
    let end = body.find(quote)?;
    Some(xml_unescape(&body[..end]))
}

pub(super) fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "\'")
}

pub(super) fn tag_text(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let open_attr = format!("<{} ", tag);
    let close = format!("</{}>", tag);
    let lower = block.to_ascii_lowercase();
    let start = lower.find(&open).or_else(|| lower.find(&open_attr))?;
    let after = block[start..].find('>')? + start + 1;
    let end = lower[after..].find(&close)? + after;
    let mut text = block[after..end].trim().to_string();
    if text.starts_with("<![CDATA[") && text.ends_with("]]>") {
        text = text[9..text.len() - 3].to_string();
    }
    Some(xml_unescape(&text))
}

pub(super) fn parse_newznab_xml(xml: &str) -> Option<Value> {
    let lower = xml.to_ascii_lowercase();
    let mut items = Vec::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<item") {
        let start = pos + rel;
        let Some(end_rel) = lower[start..].find("</item>") else {
            break;
        };
        let end = start + end_rel;
        let block = &xml[start..end];
        let title = tag_text(block, "title").unwrap_or_default();
        let link = tag_text(block, "link")
            .or_else(|| enclosure_url(block))
            .unwrap_or_default();
        if !title.is_empty() && !link.is_empty() {
            let mut obj = serde_json::Map::new();
            obj.insert("title".into(), Value::String(title));
            obj.insert("link".into(), Value::String(link));
            if let Some(g) = tag_text(block, "guid") {
                obj.insert("guid".into(), Value::String(g));
            }
            if let Some(d) = tag_text(block, "pubDate") {
                obj.insert("pubDate".into(), Value::String(d));
            }
            if let Some(size) = enclosure_length(block).or_else(|| tag_text(block, "size")) {
                obj.insert("size".into(), Value::String(size));
            }
            if let Some(grabs) = newznab_attr(block, "grabs") {
                if let Ok(n) = grabs.parse::<i64>() {
                    obj.insert("grabs".into(), Value::from(n));
                }
            }
            items.push(Value::Object(obj));
        }
        pos = end + 7;
    }
    if items.is_empty() {
        return None;
    }
    Some(serde_json::json!({ "channel": { "item": items } }))
}

pub(super) fn enclosure_url(block: &str) -> Option<String> {
    let lower = block.to_ascii_lowercase();
    let start = lower.find("<enclosure")?;
    let end = block[start..].find('>')? + start;
    attr_value(&block[start..end], "url")
}

pub(super) fn enclosure_length(block: &str) -> Option<String> {
    let lower = block.to_ascii_lowercase();
    let start = lower.find("<enclosure")?;
    let end = block[start..].find('>')? + start;
    attr_value(&block[start..end], "length")
}

pub(super) fn newznab_attr(block: &str, name: &str) -> Option<String> {
    let lower = block.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<newznab:attr") {
        let start = pos + rel;
        let end = block[start..].find('>')? + start;
        let tag = &block[start..end];
        if attr_value(tag, "name").as_deref() == Some(name) {
            return attr_value(tag, "value");
        }
        pos = end + 1;
    }
    None
}

pub(crate) fn xml_error(xml: &str) -> Option<(String, String)> {
    let lower = xml.to_ascii_lowercase();
    let start = lower.find("<error")?;
    let tag_end = xml[start..].find('>')? + start;
    let tag = &xml[start..tag_end];
    let code = attr_value(tag, "code").unwrap_or_default();
    let desc = attr_value(tag, "description").unwrap_or_else(|| "indexer error".to_string());
    Some((code, desc))
}

pub(super) fn safe_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_digit())
        .take(5)
        .collect()
}

pub(super) fn safe_error(desc: &str) -> String {
    if crate::indexer::status::is_limit_text(desc) {
        "request limit reached".into()
    } else if desc.eq_ignore_ascii_case("incorrect parameter") {
        "Incorrect parameter".into()
    } else {
        "indexer error".into()
    }
}
