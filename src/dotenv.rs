use anyhow::{Context, Result};
use indexmap::IndexMap;
use std::path::Path;

pub fn load(path: &Path) -> Result<IndexMap<String, String>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(parse(&text))
}

/// `KEY=value` lines with optional `export`, `#` comments and single/double quotes.
pub fn parse(text: &str) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let value = if let Some(inner) = quoted(value, '"') {
            inner.replace("\\n", "\n").replace("\\\"", "\"")
        } else if let Some(inner) = quoted(value, '\'') {
            inner.to_string()
        } else {
            match value.find(" #") {
                Some(i) => value[..i].trim_end().to_string(),
                None => value.to_string(),
            }
        };
        out.insert(key.trim().to_string(), value);
    }
    out
}

fn quoted(value: &str, q: char) -> Option<&str> {
    value
        .strip_prefix(q)
        .and_then(|v| v.strip_suffix(q))
        .filter(|_| value.len() >= 2)
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses() {
        let env =
            super::parse("# c\nA=1\nexport B = two # note\nC=\"x y\\n\"\nD='$raw'\nnot a line\n");
        assert_eq!(env["A"], "1");
        assert_eq!(env["B"], "two");
        assert_eq!(env["C"], "x y\n");
        assert_eq!(env["D"], "$raw");
        assert_eq!(env.len(), 4);
    }
}
