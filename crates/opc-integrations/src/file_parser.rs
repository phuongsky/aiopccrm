//! Pure-Rust file parser for AI-OPC Knowledge Base ingestion.
//!
//! Supports `.txt`, `.md`, `.csv`, `.tsv`, `.log`, `.json`, `.html`, `.htm`,
//! `.xml`, `.docx`, `.xlsx`, and `.pdf` using self-contained Base64, RFC 1951
//! Inflate, and ZIP Central Directory readers (no external crates required).

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ParsedFileResult {
    pub title: String,
    pub text: String,
    pub file_name: String,
    pub extension: String,
    pub char_count: usize,
}

/// Parses a base64-encoded file payload (optionally prefixed with a `data:...;base64,` URI).
pub fn parse_file_base64(file_name: &str, file_base64: &str) -> Result<ParsedFileResult, String> {
    let bytes = decode_base64(file_base64)?;
    parse_file_bytes(file_name, &bytes)
}

/// Parses raw file bytes according to the file extension of `file_name`.
pub fn parse_file_bytes(file_name: &str, bytes: &[u8]) -> Result<ParsedFileResult, String> {
    let clean_name = std::path::Path::new(file_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(file_name)
        .trim()
        .to_string();
    if clean_name.is_empty() {
        return Err("fileName must not be empty".to_string());
    }

    let ext = std::path::Path::new(&clean_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    let title = std::path::Path::new(&clean_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Untitled")
        .to_string();

    let raw_text = match ext.as_str() {
        "txt" | "md" | "markdown" | "csv" | "tsv" | "log" | "json" | "yaml" | "yml" => {
            String::from_utf8_lossy(bytes).to_string()
        }
        "html" | "htm" => extract_html_text(&String::from_utf8_lossy(bytes)),
        "xml" => extract_xml_text(&String::from_utf8_lossy(bytes)),
        "docx" => extract_docx_text(bytes)?,
        "xlsx" => extract_xlsx_text(bytes)?,
        "pdf" => extract_pdf_text(bytes)?,
        other => {
            return Err(format!("Unsupported file extension: .{other}"));
        }
    };

    let text = normalize_extracted_text(&raw_text);
    let char_count = text.chars().count();

    Ok(ParsedFileResult {
        title,
        text,
        file_name: clean_name,
        extension: ext,
        char_count,
    })
}

/// Decodes standard or URL-safe Base64 (ignoring ASCII whitespace and optional `data:...;base64,` header).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let payload = match input.find("base64,") {
        Some(idx) if input[..idx].trim_start().starts_with("data:") => &input[idx + 7..],
        _ => input,
    };

    let mut clean = Vec::with_capacity(payload.len());
    for b in payload.bytes() {
        if !b.is_ascii_whitespace() {
            clean.push(b);
        }
    }
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if clean.len() % 4 != 0 {
        return Err("Invalid base64 length".to_string());
    }

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        let c = if chunk[2] == b'=' { None } else { Some(b64_val(chunk[2])?) };
        let d = if chunk[3] == b'=' { None } else { Some(b64_val(chunk[3])?) };

        out.push((a << 2) | (b >> 4));
        if let Some(cv) = c {
            out.push((b << 4) | (cv >> 2));
            if let Some(dv) = d {
                out.push((cv << 6) | dv);
            }
        } else if d.is_some() {
            return Err("Invalid base64 padding".to_string());
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' | b'-' => Ok(62),
        b'/' | b'_' => Ok(63),
        _ => Err(format!("Invalid base64 byte: {b}")),
    }
}

fn normalize_extracted_text(s: &str) -> String {
    let mut lines = Vec::new();
    for line in s.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let trimmed = line.trim_end();
        if !trimmed.is_empty() || lines.last().is_some_and(|prev: &String| !prev.is_empty()) {
            lines.push(trimmed.to_string());
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" => Some("'".to_string()),
                "nbsp" => Some(" ".to_string()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(rep) = decoded {
                out.push_str(&rep);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn strip_tag_block(input: &str, tag_name: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open = format!("<{tag_name}");
    let close = format!("</{tag_name}>");
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    while let Some(rel_start) = lower[pos..].find(&open) {
        let start = pos + rel_start;
        out.push_str(&input[pos..start]);
        if let Some(rel_end) = lower[start..].find(&close) {
            pos = start + rel_end + close.len();
        } else {
            pos = input.len();
            break;
        }
    }
    if pos < input.len() {
        out.push_str(&input[pos..]);
    }
    out
}

fn extract_html_text(html: &str) -> String {
    let no_script = strip_tag_block(html, "script");
    let no_style = strip_tag_block(&no_script, "style");
    extract_xml_text(&no_style)
}

fn extract_xml_text(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in xml.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let t = tag_buf.trim().to_ascii_lowercase();
                if t == "/p"
                    || t == "/div"
                    || t == "/li"
                    || t == "/tr"
                    || t == "/w:p"
                    || t == "/row"
                    || t.starts_with("br")
                    || t == "w:br/"
                    || t == "w:br"
                    || t == "w:cr/"
                    || t == "w:cr"
                {
                    out.push('\n');
                } else if t == "w:tab/" || t == "w:tab" || t == "/td" || t == "/th" {
                    out.push('\t');
                }
                tag_buf.clear();
            } else {
                tag_buf.push(ch);
            }
        } else if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else {
            out.push(ch);
        }
    }
    decode_xml_entities(&out)
}

struct ZipEntry {
    name: String,
    data: Vec<u8>,
}

fn read_le_u16(b: &[u8], off: usize) -> Result<u16, String> {
    let s = b.get(off..off + 2).ok_or_else(|| "Unexpected EOF (u16)".to_string())?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_le_u32(b: &[u8], off: usize) -> Result<u32, String> {
    let s = b.get(off..off + 4).ok_or_else(|| "Unexpected EOF (u32)".to_string())?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Reads all entries from a ZIP archive using Central Directory metadata so
/// entries with streaming data descriptors decompress reliably.
fn read_zip_entries(bytes: &[u8]) -> Result<Vec<ZipEntry>, String> {
    let search_start = bytes.len().saturating_sub(65_557);
    let eocd_pos = (search_start..=bytes.len().saturating_sub(22))
        .rev()
        .find(|&i| bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or_else(|| "Invalid ZIP archive: EOCD not found".to_string())?;

    let total_entries = read_le_u16(bytes, eocd_pos + 10)? as usize;
    let cd_offset = read_le_u32(bytes, eocd_pos + 16)? as usize;

    let mut entries = Vec::with_capacity(total_entries);
    let mut cursor = cd_offset;
    for _ in 0..total_entries {
        if bytes.get(cursor..cursor + 4) != Some(&[0x50, 0x4b, 0x01, 0x02]) {
            return Err("Invalid ZIP Central Directory header".to_string());
        }
        let method = read_le_u16(bytes, cursor + 10)?;
        let comp_size = read_le_u32(bytes, cursor + 20)? as usize;
        let fname_len = read_le_u16(bytes, cursor + 28)? as usize;
        let extra_len = read_le_u16(bytes, cursor + 30)? as usize;
        let comment_len = read_le_u16(bytes, cursor + 32)? as usize;
        let local_off = read_le_u32(bytes, cursor + 42)? as usize;

        let name_slice = bytes
            .get(cursor + 46..cursor + 46 + fname_len)
            .ok_or_else(|| "ZIP entry name out of bounds".to_string())?;
        let name = String::from_utf8_lossy(name_slice).to_string();
        cursor += 46 + fname_len + extra_len + comment_len;

        if name.ends_with('/') {
            continue;
        }
        if bytes.get(local_off..local_off + 4) != Some(&[0x50, 0x4b, 0x03, 0x04]) {
            return Err(format!("Invalid ZIP local header for {name}"));
        }
        let local_fname_len = read_le_u16(bytes, local_off + 26)? as usize;
        let local_extra_len = read_le_u16(bytes, local_off + 28)? as usize;
        let data_start = local_off + 30 + local_fname_len + local_extra_len;
        let comp_slice = bytes
            .get(data_start..data_start + comp_size)
            .ok_or_else(|| format!("ZIP entry data out of bounds for {name}"))?;

        let data = match method {
            0 => comp_slice.to_vec(),
            8 => inflate_raw(comp_slice)?,
            other => return Err(format!("Unsupported ZIP compression method {other} for {name}")),
        };
        entries.push(ZipEntry { name, data });
    }
    Ok(entries)
}

fn extract_docx_text(bytes: &[u8]) -> Result<String, String> {
    let entries = read_zip_entries(bytes)?;
    let doc = entries
        .iter()
        .find(|e| e.name == "word/document.xml")
        .ok_or_else(|| "DOCX missing word/document.xml".to_string())?;
    let xml = String::from_utf8_lossy(&doc.data);
    Ok(extract_xml_text(&xml))
}

fn extract_tag_contents<'a>(src: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut items = Vec::new();
    let mut pos = 0;
    while let Some(rel_start) = src[pos..].find(&open) {
        let tag_start = pos + rel_start;
        let Some(rel_gt) = src[tag_start..].find('>') else {
            break;
        };
        if rel_gt > 0 && src.as_bytes()[tag_start + rel_gt - 1] == b'/' {
            pos = tag_start + rel_gt + 1;
            continue;
        }
        let body_start = tag_start + rel_gt + 1;
        let Some(rel_close) = src[body_start..].find(&close) else {
            break;
        };
        items.push(&src[body_start..body_start + rel_close]);
        pos = body_start + rel_close + close.len();
    }
    items
}

fn extract_xlsx_text(bytes: &[u8]) -> Result<String, String> {
    let entries = read_zip_entries(bytes)?;
    let shared_strings: Vec<String> = entries
        .iter()
        .find(|e| e.name == "xl/sharedStrings.xml")
        .map(|entry| {
            let xml = String::from_utf8_lossy(&entry.data);
            extract_tag_contents(&xml, "si")
                .into_iter()
                .map(|si| {
                    let parts = extract_tag_contents(si, "t");
                    if parts.is_empty() {
                        extract_xml_text(si)
                    } else {
                        decode_xml_entities(&parts.concat())
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let mut sheets: Vec<&ZipEntry> = entries
        .iter()
        .filter(|e| e.name.starts_with("xl/worksheets/sheet") && e.name.ends_with(".xml"))
        .collect();
    sheets.sort_by(|a, b| a.name.cmp(&b.name));

    if sheets.is_empty() {
        return Err("XLSX contains no worksheets".to_string());
    }

    let mut out_sections = Vec::new();
    for sheet in sheets {
        let xml = String::from_utf8_lossy(&sheet.data);
        let mut rows_out = Vec::new();
        for row_body in extract_tag_contents(&xml, "row") {
            let mut cells_out = Vec::new();
            let mut pos = 0;
            while let Some(rel_c) = row_body[pos..].find("<c") {
                let c_start = pos + rel_c;
                let Some(rel_gt) = row_body[c_start..].find('>') else {
                    break;
                };
                let open_tag = &row_body[c_start..c_start + rel_gt];
                if open_tag.ends_with('/') {
                    pos = c_start + rel_gt + 1;
                    continue;
                }
                let body_start = c_start + rel_gt + 1;
                let Some(rel_close) = row_body[body_start..].find("</c>") else {
                    break;
                };
                let cell_body = &row_body[body_start..body_start + rel_close];
                pos = body_start + rel_close + 4;

                let is_shared = open_tag.contains("t=\"s\"") || open_tag.contains("t='s'");
                let is_inline =
                    open_tag.contains("t=\"inlineStr\"") || open_tag.contains("t='inlineStr'");
                let val = if is_shared {
                    extract_tag_contents(cell_body, "v")
                        .first()
                        .and_then(|idx_str| idx_str.trim().parse::<usize>().ok())
                        .and_then(|idx| shared_strings.get(idx).cloned())
                        .unwrap_or_default()
                } else if is_inline {
                    let ts = extract_tag_contents(cell_body, "t");
                    decode_xml_entities(&ts.concat())
                } else {
                    extract_tag_contents(cell_body, "v")
                        .first()
                        .map(|v| decode_xml_entities(v.trim()))
                        .unwrap_or_default()
                };
                if !val.is_empty() {
                    cells_out.push(val);
                }
            }
            if !cells_out.is_empty() {
                rows_out.push(cells_out.join("\t"));
            }
        }
        if !rows_out.is_empty() {
            out_sections.push(rows_out.join("\n"));
        }
    }

    Ok(out_sections.join("\n\n"))
}

fn extract_pdf_text(bytes: &[u8]) -> Result<String, String> {
    if !bytes.windows(4).any(|w| w == b"%PDF") {
        return Err("Invalid PDF header".to_string());
    }

    let mut extracted = Vec::new();
    let mut cursor = 0;
    while let Some(stream_pos) = find_bytes(&bytes[cursor..], b"stream") {
        let s_idx = cursor + stream_pos;
        let dict_window = &bytes[s_idx.saturating_sub(512)..s_idx];
        let is_flate = find_bytes(dict_window, b"/FlateDecode").is_some();

        let mut data_start = s_idx + 6;
        if bytes.get(data_start) == Some(&b'\r') {
            data_start += 1;
        }
        if bytes.get(data_start) == Some(&b'\n') {
            data_start += 1;
        } else {
            cursor = s_idx + 6;
            continue;
        }

        let Some(end_rel) = find_bytes(&bytes[data_start..], b"endstream") else {
            break;
        };
        let raw_stream = trim_trailing_crlf(&bytes[data_start..data_start + end_rel]);
        cursor = data_start + end_rel + 9;

        let decoded_bytes = if is_flate {
            inflate_zlib(raw_stream).or_else(|_| inflate_raw(raw_stream))
        } else {
            Ok(raw_stream.to_vec())
        };

        if let Ok(content) = decoded_bytes {
            let chunk = extract_pdf_content_ops(&content);
            if !chunk.trim().is_empty() {
                extracted.push(chunk);
            }
        }
    }

    if extracted.is_empty() {
        let direct = extract_pdf_content_ops(bytes);
        if !direct.trim().is_empty() {
            extracted.push(direct);
        }
    }

    Ok(extracted.join("\n"))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn trim_trailing_crlf(mut b: &[u8]) -> &[u8] {
    while matches!(b.last(), Some(b'\r' | b'\n')) {
        b = &b[..b.len() - 1];
    }
    b
}

/// Extracts literal `(text)` and array `[(a) -20 (b)]` PDF text strings rendered by Tj/TJ/'/".
fn extract_pdf_content_ops(content: &[u8]) -> String {
    let mut out = String::new();
    let mut in_bt = false;
    let mut current_line = String::new();
    let mut i = 0;

    while i < content.len() {
        if content[i..].starts_with(b"BT") && is_pdf_delim(content, i.wrapping_sub(1), i + 2) {
            in_bt = true;
            i += 2;
            continue;
        }
        if content[i..].starts_with(b"ET") && is_pdf_delim(content, i.wrapping_sub(1), i + 2) {
            if !current_line.trim().is_empty() {
                out.push_str(current_line.trim_end());
                out.push('\n');
            }
            current_line.clear();
            in_bt = false;
            i += 2;
            continue;
        }

        if in_bt && content[i] == b'(' {
            let (lit, next_i) = parse_pdf_literal(content, i);
            current_line.push_str(&lit);
            i = next_i;
            continue;
        }

        if in_bt && (content[i..].starts_with(b"T*") || content[i..].starts_with(b"Td") || content[i..].starts_with(b"TD")) {
            if !current_line.trim().is_empty() {
                out.push_str(current_line.trim_end());
                out.push('\n');
                current_line.clear();
            }
        }

        i += 1;
    }
    if !current_line.trim().is_empty() {
        out.push_str(current_line.trim_end());
    }
    out
}

fn is_pdf_delim(buf: &[u8], prev_idx: usize, next_idx: usize) -> bool {
    let prev_ok = prev_idx >= buf.len() || buf[prev_idx].is_ascii_whitespace();
    let next_ok = next_idx >= buf.len() || buf[next_idx].is_ascii_whitespace();
    prev_ok && next_ok
}

fn parse_pdf_literal(buf: &[u8], start: usize) -> (String, usize) {
    let mut out = String::new();
    let mut depth = 0usize;
    let mut i = start;
    while i < buf.len() {
        let b = buf[i];
        if b == b'(' {
            if depth > 0 {
                out.push('(');
            }
            depth += 1;
            i += 1;
        } else if b == b')' {
            depth = depth.saturating_sub(1);
            i += 1;
            if depth == 0 {
                break;
            }
            out.push(')');
        } else if b == b'\\' && i + 1 < buf.len() {
            let esc = buf[i + 1];
            match esc {
                b'n' => {
                    out.push('\n');
                    i += 2;
                }
                b'r' => {
                    out.push('\r');
                    i += 2;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                }
                b'(' | b')' | b'\\' => {
                    out.push(esc as char);
                    i += 2;
                }
                b'0'..=b'7' => {
                    let mut oct = (esc - b'0') as u8;
                    let mut consumed = 2;
                    for k in 0..2 {
                        if let Some(&d @ b'0'..=b'7') = buf.get(i + 2 + k) {
                            oct = (oct << 3) | (d - b'0');
                            consumed += 1;
                        } else {
                            break;
                        }
                    }
                    out.push(oct as char);
                    i += consumed;
                }
                _ => {
                    out.push(esc as char);
                    i += 2;
                }
            }
        } else {
            out.push(b as char);
            i += 1;
        }
    }
    (out, i)
}

// ---------------------------------------------------------------------------
// Minimal RFC 1951 Inflate & RFC 1950 Zlib decoder (pure Rust)
// ---------------------------------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn ensure(&mut self, n: u8) -> Result<(), String> {
        while self.bit_cnt < n {
            let b = *self
                .data
                .get(self.byte_pos)
                .ok_or_else(|| "Unexpected EOF in deflate stream".to_string())?;
            self.byte_pos += 1;
            self.bit_buf |= (b as u32) << self.bit_cnt;
            self.bit_cnt += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let val = self.bit_buf & ((1u32 << n) - 1);
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(val)
    }

    fn read_bit(&mut self) -> Result<u32, String> {
        self.read_bits(1)
    }

    fn align_byte(&mut self) {
        let discard = self.bit_cnt % 8;
        self.bit_buf >>= discard;
        self.bit_cnt -= discard;
    }

    fn read_aligned_u16(&mut self) -> Result<u16, String> {
        let lo = self.read_bits(8)?;
        let hi = self.read_bits(8)?;
        Ok((lo | (hi << 8)) as u16)
    }
}

struct HuffTable {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return Err("Huffman code length > 15".to_string());
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        for len in 1..15 {
            offsets[len + 1] = offsets[len] + counts[len];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize] as usize;
                offsets[len as usize] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: usize = 0;
        for len in 1..=15 {
            code |= reader.read_bit()? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err("Invalid Huffman code in deflate stream".to_string())
    }
}

/// Decompresses an RFC 1950 zlib stream.
pub fn inflate_zlib(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.len() < 2 {
        return Err("Zlib stream too short".to_string());
    }
    let cmf = input[0];
    let flg = input[1];
    if (cmf & 0x0f) != 8 || (((cmf as u16) * 256 + flg as u16) % 31) != 0 {
        return Err("Invalid zlib header".to_string());
    }
    let mut start = 2;
    if (flg & 0x20) != 0 {
        start += 4;
    }
    if start > input.len() {
        return Err("Truncated zlib header".to_string());
    }
    inflate_raw(&input[start..])
}

/// Decompresses a raw RFC 1951 deflate stream.
pub fn inflate_raw(input: &[u8]) -> Result<Vec<u8>, String> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut reader = BitReader::new(input);
    let mut out = Vec::new();

    loop {
        let bfinal = reader.read_bit()?;
        let btype = reader.read_bits(2)?;

        match btype {
            0 => {
                reader.align_byte();
                let len = reader.read_aligned_u16()? as usize;
                let nlen = reader.read_aligned_u16()?;
                if (len as u16) != !nlen {
                    return Err("Corrupt stored block length in deflate stream".to_string());
                }
                for _ in 0..len {
                    out.push(reader.read_bits(8)? as u8);
                }
            }
            1 | 2 => {
                let (lit_table, dist_table) = if btype == 1 {
                    let mut lit_lens = vec![0u8; 288];
                    lit_lens[..144].fill(8);
                    lit_lens[144..256].fill(9);
                    lit_lens[256..280].fill(7);
                    lit_lens[280..288].fill(8);
                    let dist_lens = vec![5u8; 32];
                    (
                        HuffTable::from_lengths(&lit_lens)?,
                        HuffTable::from_lengths(&dist_lens)?,
                    )
                } else {
                    let hlit = reader.read_bits(5)? as usize + 257;
                    let hdist = reader.read_bits(5)? as usize + 1;
                    let hclen = reader.read_bits(4)? as usize + 4;
                    let mut cl_lens = [0u8; 19];
                    for i in 0..hclen {
                        cl_lens[CL_ORDER[i]] = reader.read_bits(3)? as u8;
                    }
                    let cl_table = HuffTable::from_lengths(&cl_lens)?;
                    let total = hlit + hdist;
                    let mut lengths = Vec::with_capacity(total);
                    while lengths.len() < total {
                        let sym = cl_table.decode(&mut reader)?;
                        match sym {
                            0..=15 => lengths.push(sym as u8),
                            16 => {
                                let prev = *lengths
                                    .last()
                                    .ok_or_else(|| "Invalid repeat in deflate lengths".to_string())?;
                                let rep = reader.read_bits(2)? as usize + 3;
                                lengths.resize(lengths.len() + rep, prev);
                            }
                            17 => {
                                let rep = reader.read_bits(3)? as usize + 3;
                                lengths.resize(lengths.len() + rep, 0);
                            }
                            18 => {
                                let rep = reader.read_bits(7)? as usize + 11;
                                lengths.resize(lengths.len() + rep, 0);
                            }
                            _ => return Err("Invalid code-length symbol".to_string()),
                        }
                    }
                    if lengths.len() != total {
                        return Err("Oversubscribed code-length stream".to_string());
                    }
                    (
                        HuffTable::from_lengths(&lengths[..hlit])?,
                        HuffTable::from_lengths(&lengths[hlit..])?,
                    )
                };

                loop {
                    let sym = lit_table.decode(&mut reader)?;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let l_idx = (sym - 257) as usize;
                        if l_idx >= LEN_BASE.len() {
                            return Err("Invalid deflate length symbol".to_string());
                        }
                        let length =
                            LEN_BASE[l_idx] as usize + reader.read_bits(LEN_EXTRA[l_idx])? as usize;
                        let d_sym = dist_table.decode(&mut reader)? as usize;
                        if d_sym >= DIST_BASE.len() {
                            return Err("Invalid deflate distance symbol".to_string());
                        }
                        let dist =
                            DIST_BASE[d_sym] as usize + reader.read_bits(DIST_EXTRA[d_sym])? as usize;
                        if dist == 0 || dist > out.len() {
                            return Err("Deflate distance out of bounds".to_string());
                        }
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return Err("Reserved deflate block type".to_string()),
        }

        if bfinal == 1 {
            break;
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_b64(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0];
            let b1 = *chunk.get(1).unwrap_or(&0);
            let b2 = *chunk.get(2).unwrap_or(&0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(b2 & 0x3f) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    /// Builds a minimal stored-entry ZIP archive for testing DOCX/XLSX parsers.
    fn build_stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut cd = Vec::new();
        for &(name, data) in files {
            let local_off = buf.len() as u32;
            let name_bytes = name.as_bytes();
            let size = data.len() as u32;

            // Local file header
            buf.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
            buf.extend_from_slice(&0u16.to_le_bytes()); // flags
            buf.extend_from_slice(&0u16.to_le_bytes()); // stored method
            buf.extend_from_slice(&0u32.to_le_bytes()); // mod time/date
            buf.extend_from_slice(&0u32.to_le_bytes()); // crc32 (unused by reader)
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(name_bytes);
            buf.extend_from_slice(data);

            // Central directory entry
            cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }

        let cd_offset = buf.len() as u32;
        let cd_size = cd.len() as u32;
        buf.extend_from_slice(&cd);

        // EOCD
        buf.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(files.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(files.len() as u16).to_le_bytes());
        buf.extend_from_slice(&cd_size.to_le_bytes());
        buf.extend_from_slice(&cd_offset.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf
    }

    #[test]
    fn parse_txt_and_html_base64() {
        let md_b64 = encode_b64(b"# Hello SOP\n\nStep 1 & 2");
        let md_res = parse_file_base64("onboarding-sop.md", &md_b64).unwrap();
        assert_eq!(md_res.title, "onboarding-sop");
        assert_eq!(md_res.extension, "md");
        assert!(md_res.text.contains("# Hello SOP"));

        let html_b64 = encode_b64(
            b"<html><script>alert(1)</script><body><p>Welcome &amp; Grow</p></body></html>",
        );
        let html_res = parse_file_base64("guide.html", &format!("data:text/html;base64,{html_b64}"))
            .unwrap();
        assert_eq!(html_res.title, "guide");
        assert_eq!(html_res.text, "Welcome & Grow");
    }

    #[test]
    fn parse_docx_zip_archive() {
        let doc_xml = br#"<?xml version="1.0"?><w:document><w:body><w:p><w:r><w:t>SOP Revenue</w:t></w:r></w:p><w:p><w:r><w:t>Target &amp; KPI</w:t></w:r></w:p></w:body></w:document>"#;
        let zip_bytes = build_stored_zip(&[("word/document.xml", doc_xml)]);
        let res = parse_file_bytes("playbook.docx", &zip_bytes).unwrap();
        assert_eq!(res.title, "playbook");
        assert!(res.text.contains("SOP Revenue"));
        assert!(res.text.contains("Target & KPI"));
    }

    #[test]
    fn parse_xlsx_shared_strings_and_rows() {
        let shared = br#"<?xml version="1.0"?><sst><si><t>Product</t></si><si><t>MRR</t></si></sst>"#;
        let sheet1 = br#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>CRM</t></is></c><c r="B2"><v>4900</v></c></row></sheetData></worksheet>"#;
        let zip_bytes = build_stored_zip(&[
            ("xl/sharedStrings.xml", shared),
            ("xl/worksheets/sheet1.xml", sheet1),
        ]);
        let res = parse_file_bytes("metrics.xlsx", &zip_bytes).unwrap();
        assert_eq!(res.title, "metrics");
        assert!(res.text.contains("Product\tMRR"));
        assert!(res.text.contains("CRM\t4900"));
    }

    #[test]
    fn parse_generated_pdf_round_trip() {
        let pdf_bytes = crate::pdf_report::render_simple_pdf(
            "Quarterly AI-OPC Report",
            "Revenue grew 42% QoQ.\nAll agents stayed within budget.",
        );
        let res = parse_file_bytes("q4-report.pdf", &pdf_bytes).unwrap();
        assert_eq!(res.title, "q4-report");
        assert!(res.text.contains("Quarterly AI-OPC Report"));
        assert!(res.text.contains("Revenue grew 42% QoQ."));
        assert!(res.text.contains("All agents stayed within budget."));
    }
}
