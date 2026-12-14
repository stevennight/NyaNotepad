use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    SortLinesAsc,
    SortLinesDesc,
    DeduplicateLines,
    RemoveEmptyLines,
    TrimTrailingWhitespace,
    ToUppercase,
    ToLowercase,
    FormatJsonPretty,
    MinifyJson,
}

/// Apply a high-frequency Notepad++ style text utility transform to a UTF-8 string.
pub fn apply_transform(input: &str, transform: TextTransform) -> Result<String, String> {
    match transform {
        TextTransform::SortLinesAsc => {
            let mut lines: Vec<&str> = input.lines().collect();
            lines.sort();
            Ok(lines.join("\n"))
        }
        TextTransform::SortLinesDesc => {
            let mut lines: Vec<&str> = input.lines().collect();
            lines.sort_by(|a, b| b.cmp(a));
            Ok(lines.join("\n"))
        }
        TextTransform::DeduplicateLines => {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for line in input.lines() {
                if seen.insert(line) {
                    out.push(line);
                }
            }
            Ok(out.join("\n"))
        }
        TextTransform::RemoveEmptyLines => {
            let out: Vec<&str> = input
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            Ok(out.join("\n"))
        }
        TextTransform::TrimTrailingWhitespace => {
            let out: Vec<&str> = input.lines().map(|l| l.trim_end()).collect();
            Ok(out.join("\n"))
        }
        TextTransform::ToUppercase => Ok(input.to_uppercase()),
        TextTransform::ToLowercase => Ok(input.to_lowercase()),
        TextTransform::FormatJsonPretty => {
            let val: serde_json::Value =
                serde_json::from_str(input).map_err(|e| format!("JSON 解析失败: {e}"))?;
            serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
        }
        TextTransform::MinifyJson => {
            let val: serde_json::Value =
                serde_json::from_str(input).map_err(|e| format!("JSON 解析失败: {e}"))?;
            serde_json::to_string(&val).map_err(|e| e.to_string())
        }
    }
}
