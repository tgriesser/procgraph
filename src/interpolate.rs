use anyhow::{Result, anyhow, bail};

/// How to treat a `${NAME}` whose name the lookup doesn't know.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unknown {
    /// Expand to the empty string, like a shell does.
    Empty,
    /// Leave `${NAME...}` untouched so a later stage (the shell) can expand it.
    Keep,
}

/// Expands `$NAME`, `${NAME}`, `${NAME:-default}`, `${NAME:?message}` and `$$` (a literal `$`).
pub fn interpolate(
    input: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    unknown: Unknown,
) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(stripped) = after.strip_prefix('$') {
            out.push_str(if unknown == Unknown::Keep { "$$" } else { "$" });
            rest = stripped;
        } else if let Some(body_and_rest) = after.strip_prefix('{') {
            let end = find_close(body_and_rest)
                .ok_or_else(|| anyhow!("unterminated `${{` in {input:?}"))?;
            let body = &body_and_rest[..end];
            match expand(body, lookup, unknown)? {
                Some(value) => out.push_str(&value),
                None => {
                    out.push_str("${");
                    out.push_str(body);
                    out.push('}');
                }
            }
            rest = &body_and_rest[end + 1..];
        } else if after.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic()) {
            let len = after
                .find(|c: char| !(c == '_' || c.is_ascii_alphanumeric()))
                .unwrap_or(after.len());
            let name = &after[..len];
            match (lookup(name), unknown) {
                (Some(v), _) => out.push_str(&v),
                (None, Unknown::Keep) => {
                    out.push('$');
                    out.push_str(name);
                }
                (None, Unknown::Empty) => {}
            }
            rest = &after[len..];
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    Ok(out)
}

fn find_close(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return Some(i),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn expand(
    body: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    unknown: Unknown,
) -> Result<Option<String>> {
    let name_len = body
        .char_indices()
        .find(|&(i, c)| !(c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())))
        .map(|(i, _)| i)
        .unwrap_or(body.len());
    let name = &body[..name_len];
    let op = &body[name_len..];
    let supported =
        !name.is_empty() && (op.is_empty() || op.starts_with(":-") || op.starts_with(":?"));
    // In Keep mode the text goes to a shell, which has many more expansion forms
    // (`${#arr[@]}`, `${!ref}`, `${x/a/b}`); leave anything we don't handle to it.
    if unknown == Unknown::Keep && !supported {
        return Ok(None);
    }
    if name.is_empty() {
        bail!("invalid variable reference `${{{body}}}`");
    }
    let value = lookup(name);
    if unknown == Unknown::Keep && value.is_none() {
        return Ok(None);
    }
    let present = value.as_deref().filter(|v| !v.is_empty());
    if op.is_empty() {
        Ok(Some(value.unwrap_or_default()))
    } else if let Some(default) = op.strip_prefix(":-") {
        match present {
            Some(v) => Ok(Some(v.to_string())),
            None => interpolate(default, lookup, unknown).map(Some),
        }
    } else if let Some(message) = op.strip_prefix(":?") {
        match present {
            Some(v) => Ok(Some(v.to_string())),
            None if message.is_empty() => bail!("{name} is required but not set"),
            None => bail!("{name}: {message}"),
        }
    } else {
        bail!("unsupported variable syntax `${{{body}}}`")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(name: &str) -> Option<String> {
        match name {
            "A" => Some("alpha".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    fn run(s: &str) -> Result<String> {
        interpolate(s, &vars, Unknown::Empty)
    }

    #[test]
    fn expands_forms() {
        assert_eq!(run("x/${A}/y").unwrap(), "x/alpha/y");
        assert_eq!(run("${MISSING}").unwrap(), "");
        assert_eq!(run("${MISSING:-d}").unwrap(), "d");
        assert_eq!(run("${EMPTY:-d}").unwrap(), "d");
        assert_eq!(run("${MISSING:-${A}}").unwrap(), "alpha");
        assert_eq!(run("$$HOME and $A/$MISSING.").unwrap(), "$HOME and alpha/.");
        assert!(
            run("${MISSING:?set it}")
                .unwrap_err()
                .to_string()
                .contains("set it")
        );
        assert!(run("${A").is_err());
    }

    #[test]
    fn keep_mode_leaves_unknowns_for_the_shell() {
        let s = interpolate("${A} $A ${i} $i ${HOME:-x} $$", &vars, Unknown::Keep).unwrap();
        assert_eq!(s, "alpha alpha ${i} $i ${HOME:-x} $$");
    }

    #[test]
    fn keep_mode_leaves_other_shell_expansions_alone() {
        let shell = "${#arr[@]} ${arr[*]} ${!ref} ${1} ${A^^} ${A/a/b} ${A%%.*}";
        assert_eq!(interpolate(shell, &vars, Unknown::Keep).unwrap(), shell);
        assert!(run("${#arr[@]}").is_err());
        assert!(run("${A/a/b}").is_err());
    }
}
