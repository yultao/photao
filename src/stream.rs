use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::sync::mpsc::Sender;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

pub const API_BASE: &str = "http://localhost:9090/v1";

const IMAGE_EXTS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".svg", ".tif", ".tiff",
];

#[derive(Clone)]
pub struct Turn {
    pub role: String,
    pub content: String,
}

pub enum StreamMsg {
    Delta(String),
    Context(String),
    Done,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteModel {
    pub id: String,
    pub name: String,
}

#[allow(dead_code)]
pub fn list_models() -> Result<Vec<RemoteModel>, String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    let url = format!("{API_BASE}/models");
    let response = client
        .get(&url)
        .send()
        .map_err(|error| format!("Could not reach {url}: {error}"))?;
    let status = response.status();
    let text = response
        .text()
        .map_err(|error| format!("Could not read {url}: {error}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }
    parse_models(&text)
}

pub fn parse_models(body: &str) -> Result<Vec<RemoteModel>, String> {
    let parsed: ModelsBody =
        serde_json::from_str(body).map_err(|error| format!("Could not read models: {error}"))?;
    let models = parsed
        .data
        .into_iter()
        .filter_map(|model| {
            let id = model.id.trim().to_string();
            if id.is_empty() {
                None
            } else {
                let name = model
                    .name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| id.clone());
                Some(RemoteModel { id, name })
            }
        })
        .collect();
    Ok(models)
}

#[derive(Deserialize)]
struct ModelsBody {
    #[serde(default)]
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    #[serde(default)]
    id: String,
    name: Option<String>,
}

pub fn spawn(model: String, messages: Vec<Turn>, tx: Sender<StreamMsg>) {
    std::thread::spawn(move || {
        if let Err(error) = read_stream(&model, &messages, &tx) {
            let _ = tx.send(StreamMsg::Error(error));
        }
    });
}

fn read_stream(model: &str, messages: &[Turn], tx: &Sender<StreamMsg>) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|error| error.to_string())?;
    let body = serde_json::json!({
        "model": model,
        "messages": messages
            .iter()
            .map(|turn| serde_json::json!({
                "role": turn.role,
                "content": turn.content,
            }))
            .collect::<Vec<_>>(),
        "stream": true,
    });
    let response = client
        .post(format!("{API_BASE}/chat/completions"))
        .json(&body)
        .send()
        .map_err(|error| format!("Could not reach {API_BASE}/chat/completions: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().unwrap_or_default();
        return Err(format!("HTTP {status}: {text}"));
    }

    let mut reader = BufReader::new(response);
    let mut parser = SseParser::default();
    let mut buf = [0u8; 2048];
    loop {
        let read = reader.read(&mut buf).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&buf[..read]);
        for item in parser.push(&text) {
            let message = match item {
                SseItem::Delta(text) => StreamMsg::Delta(text),
                SseItem::Context(text) => StreamMsg::Context(text),
                SseItem::Done => StreamMsg::Done,
            };
            let finished = matches!(message, StreamMsg::Done);
            if tx.send(message).is_err() {
                return Ok(());
            }
            if finished {
                return Ok(());
            }
        }
    }
    let _ = tx.send(StreamMsg::Done);
    Ok(())
}

#[derive(Default)]
pub struct SseParser {
    buffer: String,
}

#[derive(Debug)]
pub enum SseItem {
    Delta(String),
    Context(String),
    Done,
}

impl SseParser {
    pub fn push(&mut self, chunk: &str) -> Vec<SseItem> {
        self.buffer.push_str(chunk);
        let mut items = Vec::new();
        while let Some(frame) = take_frame(&mut self.buffer) {
            if frame == "[DONE]" {
                items.push(SseItem::Done);
                continue;
            }
            let Ok(chunk) = serde_json::from_str::<StreamChunk>(&frame) else {
                continue;
            };
            for choice in chunk.choices {
                if let Some(text) = choice
                    .delta
                    .content
                    .as_deref()
                    .filter(|text| !text.is_empty())
                {
                    items.push(SseItem::Delta(text.to_string()));
                }
            }
            if !chunk.agent_messages.is_empty() {
                let text = messages_to_text(&chunk.agent_messages);
                if !text.is_empty() {
                    items.push(SseItem::Context(text));
                }
            }
        }
        items
    }
}

#[derive(Deserialize)]
struct StreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
    #[serde(default)]
    agent_messages: Vec<Value>,
}

#[derive(Deserialize)]
struct StreamChoice {
    #[serde(default)]
    delta: StreamDelta,
}

#[derive(Deserialize, Default)]
struct StreamDelta {
    content: Option<String>,
}

fn messages_to_text(messages: &[Value]) -> String {
    let mut out = String::new();
    for message in messages {
        // The final event repeats the whole thread, including the reply already
        // streamed as deltas. Only tool payloads are extra.
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        if role != "tool" {
            continue;
        }
        if let Some(content) = message.get("content") {
            let text = content_to_text(content);
            if !text.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&text);
            }
        }
    }
    out
}

fn content_to_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(content_to_text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                return text.to_string();
            }
            serde_json::to_string(value).unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn take_frame(buffer: &mut String) -> Option<String> {
    let split = buffer.find("\n\n").or_else(|| buffer.find("\r\n\r\n"))?;
    let raw = buffer[..split].to_string();
    let rest = if buffer[split..].starts_with("\r\n\r\n") {
        split + 4
    } else {
        split + 2
    };
    *buffer = buffer[rest..].to_string();

    let mut data = String::new();
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(payload) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(payload.trim_start());
        }
    }
    if data.is_empty() {
        None
    } else {
        Some(data)
    }
}

/// Image paths found inside JSON in `text`.
/// `None` means the reply has no JSON value. An empty list means JSON was present
/// but it did not contain an image path.
pub fn json_image_paths(text: &str) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut saw_json = false;
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '{' || ch == '[' {
            let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
            if let Some(Ok(value)) = stream.next() {
                saw_json = true;
                walk_json(&value, &mut found, &mut seen);
                index += stream.byte_offset().max(ch.len_utf8());
                continue;
            }
        }
        index += ch.len_utf8();
    }
    if saw_json {
        Some(found)
    } else {
        None
    }
}

/// Pull image file paths out of assistant text and tool JSON.
/// Quoted paths may contain spaces. Unquoted paths may not.
pub fn extract_image_paths(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    scan_json_values(text, &mut found, &mut seen);
    scan_quoted(text, &mut found, &mut seen);
    scan_loose(text, &mut found, &mut seen);
    found
}

fn push_path(path: &str, found: &mut Vec<String>, seen: &mut HashSet<String>) {
    let path = path
        .trim()
        .trim_matches(|ch| matches!(ch, '"' | '\'' | '`'));
    let path = path.trim_end_matches(|ch: char| ch == ',' || ch == ';' || ch == ')');
    if looks_like_image_path(path) && seen.insert(path.to_string()) {
        found.push(path.to_string());
    }
}

fn looks_like_image_path(path: &str) -> bool {
    if path.len() < 5 || path.len() > 1024 || path.contains('\n') {
        return false;
    }
    let base = path.split(['?', '#']).next().unwrap_or(path);
    let lower = base.to_ascii_lowercase();
    let ext_ok = IMAGE_EXTS.iter().any(|ext| lower.ends_with(ext));
    ext_ok && (path.contains('/') || path.contains('\\'))
}

fn scan_json_values(text: &str, found: &mut Vec<String>, seen: &mut HashSet<String>) {
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '{' || ch == '[' {
            let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
            if let Some(Ok(value)) = stream.next() {
                let consumed = stream.byte_offset();
                walk_json(&value, found, seen);
                index += consumed.max(ch.len_utf8());
                continue;
            }
        }
        index += ch.len_utf8();
    }
}

fn walk_json(value: &Value, found: &mut Vec<String>, seen: &mut HashSet<String>) {
    match value {
        Value::String(text) => consider_string(text, found, seen),
        Value::Array(items) => {
            for item in items {
                walk_json(item, found, seen);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                walk_json(item, found, seen);
            }
        }
        _ => {}
    }
}

fn consider_string(text: &str, found: &mut Vec<String>, seen: &mut HashSet<String>) {
    if looks_like_image_path(text) {
        push_path(text, found, seen);
        return;
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        walk_json(&value, found, seen);
        return;
    }
    scan_quoted(text, found, seen);
    scan_loose(text, found, seen);
}

fn scan_quoted(text: &str, found: &mut Vec<String>, seen: &mut HashSet<String>) {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut index = 0;
    while index < chars.len() {
        let (start, ch) = chars[index];
        if ch == '"' || ch == '\'' {
            if let Some(end_at) = chars
                .iter()
                .skip(index + 1)
                .position(|(_, next)| *next == ch)
            {
                let end = chars[index + 1 + end_at].0;
                let inner = &text[start + ch.len_utf8()..end];
                if let Ok(unescaped) = serde_json::from_str::<String>(&format!("\"{inner}\"")) {
                    push_path(&unescaped, found, seen);
                } else {
                    push_path(inner, found, seen);
                }
                index += end_at + 2;
                continue;
            }
        }
        index += 1;
    }
}

fn scan_loose(text: &str, found: &mut Vec<String>, seen: &mut HashSet<String>) {
    let mut start: Option<usize> = None;
    for (index, ch) in text.char_indices() {
        if is_path_char(ch) {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(from) = start.take() {
            push_path(&text[from..index], found, seen);
        }
    }
    if let Some(from) = start {
        push_path(&text[from..], found, seen);
    }
}

fn is_path_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
        || matches!(
            ch,
            '/' | '\\' | '.' | '_' | '-' | ':' | '~' | '+' | '%' | '@'
        )
}

pub fn image_size(path: &str) -> Option<(u16, u16)> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 32];
    let read = file.read(&mut header).ok()?;
    if read >= 24 && header.starts_with(b"\x89PNG\r\n\x1a\n") {
        let width = u32::from_be_bytes(header[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(header[20..24].try_into().ok()?);
        return Some((fit_dim(width)?, fit_dim(height)?));
    }
    if read >= 2 && header[0] == 0xFF && header[1] == 0xD8 {
        return jpeg_size(&mut file);
    }
    None
}

fn fit_dim(value: u32) -> Option<u16> {
    u16::try_from(value).ok().filter(|value| *value > 0)
}

fn jpeg_size(file: &mut File) -> Option<(u16, u16)> {
    file.seek(SeekFrom::Start(2)).ok()?;
    loop {
        let marker = next_marker(file)?;
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            continue;
        }
        let mut len_buf = [0u8; 2];
        file.read_exact(&mut len_buf).ok()?;
        let len = u16::from_be_bytes(len_buf);
        if len < 2 {
            return None;
        }
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let mut sof = [0u8; 5];
            file.read_exact(&mut sof).ok()?;
            let height = u16::from_be_bytes([sof[1], sof[2]]);
            let width = u16::from_be_bytes([sof[3], sof[4]]);
            if width == 0 || height == 0 {
                return None;
            }
            return Some((width, height));
        }
        file.seek(SeekFrom::Current(i64::from(len - 2))).ok()?;
    }
}

fn next_marker(file: &mut File) -> Option<u8> {
    let mut byte = [0u8; 1];
    loop {
        file.read_exact(&mut byte).ok()?;
        if byte[0] != 0xFF {
            continue;
        }
        loop {
            file.read_exact(&mut byte).ok()?;
            if byte[0] != 0xFF {
                return Some(byte[0]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_paths_from_json_and_prose() {
        let text = r#"
            Compare them.
            {"images":["/tmp/diag one.png","/tmp/diag2.png"]}
            Also see /var/shots/diff.jpg and "C:\pics\topology.jpeg"
        "#;
        let paths = extract_image_paths(text);
        assert_eq!(
            paths,
            vec![
                "/tmp/diag one.png".to_string(),
                "/tmp/diag2.png".to_string(),
                r"C:\pics\topology.jpeg".to_string(),
                "/var/shots/diff.jpg".to_string(),
            ]
        );
    }

    #[test]
    fn extracts_a_path_nested_in_tool_json() {
        let text = r#"{"content":[{"type":"text","text":"{\"path\":\"/Users/yultao/Documents/screenshot/Screenshot 2026-11-20 at 5.59.44 AM.png\"}"}]}"#;
        let paths = extract_image_paths(text);
        assert_eq!(
            paths,
            vec!["/Users/yultao/Documents/screenshot/Screenshot 2026-11-20 at 5.59.44 AM.png"]
        );
    }

    #[test]
    fn parses_sse_deltas_and_agent_messages() {
        let raw = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Look \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"here.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{}}],\"agent_messages\":[{\"role\":\"user\",\"content\":\"Look here.\"},{\"role\":\"assistant\",\"content\":\"Look here.\"},{\"role\":\"tool\",\"content\":\"{\\\"images\\\":[\\\"/tmp/shot.png\\\"]}\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let mut parser = SseParser::default();
        let items = parser.push(raw);
        assert!(matches!(&items[0], SseItem::Delta(text) if text == "Look "));
        assert!(matches!(&items[1], SseItem::Delta(text) if text == "here."));
        match &items[2] {
            SseItem::Context(text) => {
                assert!(!text.contains("Look here."));
                assert_eq!(extract_image_paths(text), vec!["/tmp/shot.png".to_string()]);
            }
            other => panic!("expected context, got another item: context missing {other:?}"),
        }
        assert!(matches!(items[3], SseItem::Done));
    }

    #[test]
    fn reads_png_dimensions() {
        let path = std::env::temp_dir().join("photao-size-test.png");
        let mut bytes = vec![0u8; 24];
        bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        bytes[16..20].copy_from_slice(&32u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&16u32.to_be_bytes());
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(image_size(path.to_str().unwrap()), Some((32, 16)));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn parses_the_models_list() {
        let body = r#"{"object":"list","data":[{"id":"general","name":"General","object":"model"},{"id":"knowledge","object":"model"},{"id":"  ","name":"skip"}]}"#;
        let models = parse_models(body).unwrap();
        assert_eq!(
            models,
            vec![
                RemoteModel {
                    id: "general".to_string(),
                    name: "General".to_string(),
                },
                RemoteModel {
                    id: "knowledge".to_string(),
                    name: "knowledge".to_string(),
                },
            ]
        );
    }

    #[test]
    fn json_image_paths_ignore_prose() {
        assert!(json_image_paths("look at /tmp/shot.png").is_none());
        assert_eq!(json_image_paths(r#"{"ok":true}"#).as_deref(), Some(&[][..]));
        assert_eq!(
            json_image_paths(r#"{"images":[{"path":"/tmp/shot.png","description":"A"}]}"#).unwrap(),
            vec!["/tmp/shot.png".to_string()]
        );
    }
}
