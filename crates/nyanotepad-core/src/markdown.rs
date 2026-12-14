#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownHeading {
    pub level: u8,
    pub title: String,
    pub line_number: usize, // 1-based
    pub byte_offset: usize,
}

/// Extract ATX headings (`#` .. `######`) from Markdown text while ignoring fenced code blocks
/// (` ``` ` or `~~~`).
pub fn extract_markdown_outline(text: &str) -> Vec<MarkdownHeading> {
    let mut headings = Vec::new();
    let mut in_fence: Option<char> = None;
    let mut byte_offset = 0usize;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_start();

        if let Some(fence_ch) = in_fence {
            if trimmed.starts_with(&fence_ch.to_string().repeat(3)) {
                in_fence = None;
            }
            byte_offset += raw_line.len() + 1;
            continue;
        }

        if trimmed.starts_with("```") {
            in_fence = Some('`');
            byte_offset += raw_line.len() + 1;
            continue;
        }
        if trimmed.starts_with("~~~") {
            in_fence = Some('~');
            byte_offset += raw_line.len() + 1;
            continue;
        }

        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let rest = &trimmed[hashes..];
            if rest.starts_with(' ') || rest.starts_with('\t') {
                let title = rest.trim().trim_end_matches('#').trim().to_string();
                if !title.is_empty() {
                    headings.push(MarkdownHeading {
                        level: hashes as u8,
                        title,
                        line_number: idx + 1,
                        byte_offset,
                    });
                }
            }
        }

        byte_offset += raw_line.len() + 1;
    }

    headings
}

/// Check if a file extension represents a Markdown document.
pub fn is_markdown_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "markdown" | "mdown" | "mkd"
    )
}
