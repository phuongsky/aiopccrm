//! Pure-Rust minimal PDF 1.4 report generator.
//!
//! Produces valid multi-page A4 PDF documents using standard Type1 Helvetica
//! so reports can be exported cleanly without external PDF dependencies.

use std::fmt::Write as _;
use std::path::Path;

use crate::IntegrationError;

/// Renders a clean A4 PDF 1.4 byte buffer containing `title` and wrapped `body`.
pub fn render_simple_pdf(title: &str, body: &str) -> Vec<u8> {
    let wrapped_body = wrap_lines(&ascii_safe(body), 86);
    let safe_title = ascii_safe(title);

    // Reserve first 3 lines of page 1 for title + separator.
    let mut pages_lines: Vec<Vec<String>> = Vec::new();
    let lines_per_page = 46usize;

    let mut all_lines = Vec::new();
    if !safe_title.trim().is_empty() {
        all_lines.push(safe_title.trim().to_string());
        all_lines.push("--------------------------------------------------------------------------------------".to_string());
    }
    if wrapped_body.is_empty() {
        all_lines.push("(empty report)".to_string());
    } else {
        all_lines.extend(wrapped_body);
    }

    for chunk in all_lines.chunks(lines_per_page) {
        pages_lines.push(chunk.to_vec());
    }
    if pages_lines.is_empty() {
        pages_lines.push(vec!["AI-OPC Report".to_string()]);
    }

    let page_count = pages_lines.len();
    // Object layout:
    // 1: Catalog
    // 2: Pages
    // 3: Font (/F1 Helvetica)
    // 4..4+page_count-1: Page objects
    // 4+page_count..: Content stream objects
    let first_page_id = 4usize;
    let first_stream_id = first_page_id + page_count;

    let mut objects: Vec<(usize, Vec<u8>)> = Vec::new();

    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", first_page_id + i))
        .collect();
    objects.push((
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
    ));
    objects.push((
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        )
        .into_bytes(),
    ));
    objects.push((
        3,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ));

    for (idx, lines) in pages_lines.iter().enumerate() {
        let page_id = first_page_id + idx;
        let stream_id = first_stream_id + idx;

        objects.push((
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {stream_id} 0 R >>"
            )
            .into_bytes(),
        ));

        let mut stream_src = String::from("BT\n/F1 11 Tf\n48 790 Td\n15 TL\n");
        for (line_idx, line) in lines.iter().enumerate() {
            let esc = escape_pdf_literal(line);
            if line_idx == 0 {
                let _ = writeln!(stream_src, "({esc}) Tj");
            } else {
                let _ = writeln!(stream_src, "T* ({esc}) Tj");
            }
        }
        stream_src.push_str("ET\n");
        let stream_bytes = stream_src.into_bytes();
        let mut obj_bytes =
            format!("<< /Length {} >>\nstream\n", stream_bytes.len()).into_bytes();
        obj_bytes.extend_from_slice(&stream_bytes);
        obj_bytes.extend_from_slice(b"endstream");
        objects.push((stream_id, obj_bytes));
    }

    objects.sort_by_key(|(id, _)| *id);

    let mut pdf = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = vec![0usize; objects.len() + 1];

    for (id, body_bytes) in &objects {
        offsets[*id] = pdf.len();
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body_bytes);
        pdf.extend_from_slice(b"\nendobj\n");
    }

    let xref_offset = pdf.len();
    let total_objs = objects.len() + 1;
    let mut xref = format!("xref\n0 {total_objs}\n0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        let _ = writeln!(xref, "{offset:010} 00000 n ");
    }
    let _ = write!(
        xref,
        "trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
    );
    pdf.extend_from_slice(xref.as_bytes());
    pdf
}

/// Generates and writes a PDF report file inside `exports_dir`, returning the saved filename.
pub fn write_pdf_report_file(
    exports_dir: &str,
    filename: &str,
    title: &str,
    content: &str,
) -> Result<String, IntegrationError> {
    std::fs::create_dir_all(exports_dir)?;
    let raw_name = Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("report.pdf");
    let safe_name = if raw_name.to_ascii_lowercase().ends_with(".pdf") {
        raw_name.to_string()
    } else {
        format!("{raw_name}.pdf")
    };
    let path = Path::new(exports_dir).join(&safe_name);
    let pdf_bytes = render_simple_pdf(title, content);
    std::fs::write(path, pdf_bytes)?;
    Ok(safe_name)
}

fn escape_pdf_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            _ => out.push(ch),
        }
    }
    out
}

fn wrap_lines(input: &str, max_width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in input.replace("\r\n", "\n").replace('\r', "\n").lines() {
        if raw_line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in raw_line.split_whitespace() {
            if current.is_empty() {
                current.push_str(word);
            } else if current.len() + 1 + word.len() <= max_width {
                current.push(' ');
                current.push_str(word);
            } else {
                out.push(std::mem::take(&mut current));
                current.push_str(word);
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    out
}

fn ascii_safe(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ'
            | 'ấ' | 'ẩ' | 'ẫ' | 'ậ' => 'a',
            'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ằ' | 'Ắ' | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ầ'
            | 'Ấ' | 'Ẩ' | 'Ẫ' | 'Ậ' => 'A',
            'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => 'e',
            'È' | 'É' | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' => 'E',
            'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
            'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị' => 'I',
            'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ'
            | 'ớ' | 'ở' | 'ỡ' | 'ợ' => 'o',
            'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ồ' | 'Ố' | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ờ'
            | 'Ớ' | 'Ở' | 'Ỡ' | 'Ợ' => 'O',
            'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => 'u',
            'Ù' | 'Ú' | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự' => 'U',
            'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
            'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' => 'Y',
            'đ' => 'd',
            'Đ' => 'D',
            '\n' | '\r' | '\t' => c,
            ' '..='~' => c,
            _ => ' ',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_and_write_pdf_produces_valid_pdf_1_4() {
        let dir = std::env::temp_dir().join(format!(
            "opc_pdf_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let saved = write_pdf_report_file(
            dir.to_str().unwrap(),
            "summary",
            "Bao cao doanh thu",
            "Revenue: $12,400\nMargin: 68%",
        )
        .unwrap();
        assert_eq!(saved, "summary.pdf");

        let bytes = std::fs::read(dir.join(&saved)).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("%PDF-1.4"));
        assert!(text.contains("/Type /Catalog"));
        assert!(text.contains("Bao cao doanh thu"));
        assert!(text.contains("%%EOF"));

        let _ = std::fs::remove_dir_all(dir);
    }
}
