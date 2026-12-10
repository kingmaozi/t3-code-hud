//! Conservative fail-closed YAML frontmatter parser used for Hub ownership
//! detection in routing skills and Claude subagent Markdown files.
//!
//! Mirrors `parseOwnershipFrontmatter` in `src/hub-subagents.cjs`: validates
//! the entire frontmatter document (block mappings/sequences, quoted/plain
//! scalars, flow collections, block scalars `|` / `>`) before returning any
//! ownership fields. Rejects unquoted `:` separators in plain scalars (e.g.
//! `description: notes: work`), bad indentation, unclosed quotes/collections,
//! duplicate keys, merge keys (`<<`), tabs, aliases, and malformed structures.

use std::collections::{BTreeMap, BTreeSet};

const MAX_YAML_DEPTH: usize = 128;

/// Parsed top-level YAML frontmatter value relevant to ownership validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FrontmatterValue {
    Bool(bool),
    Str(String),
    Opaque,
}

/// Extracts `(frontmatter_yaml, body)` when `content` opens with a valid
/// `---` frontmatter block and closes with a standalone `---` line.
pub(super) fn extract_frontmatter(content: &str) -> Option<(&str, &str)> {
    let after_open = content
        .strip_prefix("---\r\n")
        .or_else(|| content.strip_prefix("---\n"))?;

    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        let trimmed_eol = line.trim_end_matches(['\r', '\n']);
        if trimmed_eol == "---" {
            let fm = &after_open[..offset];
            let body = &after_open[offset + line.len()..];
            return Some((fm, body));
        }
        offset += line.len();
    }
    if after_open[offset..].trim_end_matches('\r') == "---" {
        return Some((&after_open[..offset], ""));
    }
    None
}

fn has_disallowed_yaml_chars(source: &str) -> bool {
    source.chars().any(|ch| {
        let cp = ch as u32;
        matches!(
            cp,
            0x00..=0x08
                | 0x0B
                | 0x0C
                | 0x0E..=0x1F
                | 0x7F..=0x9F
                | 0x2028
                | 0x2029
                | 0xFFFE
                | 0xFFFF
        )
    })
}

fn is_valid_plain_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | ' ')) {
        return false;
    }
    !matches!(
        key.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "yes" | "no" | "on" | "off"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScalarErr {
    Invalid,
    Incomplete,
}

struct ScalarParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> ScalarParser<'a> {
    const fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn peek_next(&self) -> Option<char> {
        let mut iter = self.rest().chars();
        let _ = iter.next()?;
        iter.next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn ws(&mut self) -> Result<(), ScalarErr> {
        while let Some(ch) = self.peek() {
            if ch == '\t' {
                return Err(ScalarErr::Invalid);
            }
            if ch == ' ' || ch == '\n' {
                let _ = self.bump();
            } else if ch == '#' {
                let prev_ws = self.pos == 0
                    || matches!(self.src.as_bytes().get(self.pos - 1), Some(b' ' | b'\n'));
                if prev_ws {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        let _ = self.bump();
                    }
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_quoted(&mut self) -> Result<String, ScalarErr> {
        let Some(quote) = self.bump() else {
            return Err(ScalarErr::Incomplete);
        };
        if quote != '"' && quote != '\'' {
            return Err(ScalarErr::Invalid);
        }

        let mut out = String::new();
        while let Some(ch) = self.bump() {
            if ch == quote {
                if quote == '\'' && self.peek() == Some('\'') {
                    let _ = self.bump();
                    out.push('\'');
                    continue;
                }
                return Ok(out);
            }
            if quote == '"' && ch == '\\' {
                let Some(esc) = self.bump() else {
                    return Err(ScalarErr::Incomplete);
                };
                match esc {
                    '0' => out.push('\0'),
                    'a' => out.push('\x07'),
                    'b' => out.push('\x08'),
                    't' | '\t' => out.push('\t'),
                    'n' => out.push('\n'),
                    'v' => out.push('\x0B'),
                    'f' => out.push('\x0C'),
                    'r' => out.push('\r'),
                    'e' => out.push('\x1B'),
                    ' ' => out.push(' '),
                    '"' => out.push('"'),
                    '/' => out.push('/'),
                    '\\' => out.push('\\'),
                    'N' => out.push('\u{0085}'),
                    '_' => out.push('\u{00A0}'),
                    'L' => out.push('\u{2028}'),
                    'P' => out.push('\u{2029}'),
                    '\n' => {
                        while matches!(self.peek(), Some(' ' | '\t')) {
                            let _ = self.bump();
                        }
                    }
                    'x' | 'u' | 'U' => {
                        let digits = match esc {
                            'x' => 2,
                            'u' => 4,
                            _ => 8,
                        };
                        let hex = self.rest().get(..digits).ok_or(ScalarErr::Invalid)?;
                        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return Err(ScalarErr::Invalid);
                        }
                        let cp = u32::from_str_radix(hex, 16).map_err(|_| ScalarErr::Invalid)?;
                        let decoded = char::from_u32(cp).ok_or(ScalarErr::Invalid)?;
                        out.push(decoded);
                        self.pos += digits;
                    }
                    _ => return Err(ScalarErr::Invalid),
                }
            } else {
                out.push(ch);
            }
        }
        Err(ScalarErr::Incomplete)
    }

    fn parse_flow_collection(&mut self, depth: usize) -> Result<FrontmatterValue, ScalarErr> {
        let Some(open) = self.bump() else {
            return Err(ScalarErr::Incomplete);
        };
        let is_mapping = open == '{';
        let close = if is_mapping { '}' } else { ']' };
        let mut seen_keys = BTreeSet::new();

        self.ws()?;
        match self.peek() {
            None => return Err(ScalarErr::Incomplete),
            Some(c) if c == close => {
                let _ = self.bump();
                return Ok(FrontmatterValue::Opaque);
            }
            Some(_) => {}
        }

        loop {
            if is_mapping {
                self.ws()?;
                let key = match self.peek() {
                    None => return Err(ScalarErr::Incomplete),
                    Some('"' | '\'') => self.parse_quoted()?,
                    Some(_) => {
                        let start = self.pos;
                        while let Some(c) = self.peek() {
                            if c.is_whitespace() || matches!(c, ':' | ',' | '[' | ']' | '{' | '}') {
                                break;
                            }
                            let _ = self.bump();
                        }
                        let raw_key = &self.src[start..self.pos];
                        if !is_valid_plain_key(raw_key) {
                            return Err(ScalarErr::Invalid);
                        }
                        raw_key.to_owned()
                    }
                };
                if key == "<<" || !seen_keys.insert(key) {
                    return Err(ScalarErr::Invalid);
                }
                self.ws()?;
                match self.bump() {
                    None => return Err(ScalarErr::Incomplete),
                    Some(':') => {}
                    Some(_) => return Err(ScalarErr::Invalid),
                }
                let _ = self.parse_value(true, depth + 1)?;
            } else {
                let _ = self.parse_value(true, depth + 1)?;
            }

            self.ws()?;
            match self.peek() {
                None => return Err(ScalarErr::Incomplete),
                Some(c) if c == close => {
                    let _ = self.bump();
                    return Ok(FrontmatterValue::Opaque);
                }
                Some(',') => {
                    let _ = self.bump();
                    self.ws()?;
                    match self.peek() {
                        None => return Err(ScalarErr::Incomplete),
                        Some(c) if c == close => {
                            let _ = self.bump();
                            return Ok(FrontmatterValue::Opaque);
                        }
                        Some(_) => {}
                    }
                }
                Some(_) => return Err(ScalarErr::Invalid),
            }
        }
    }

    fn parse_value(&mut self, flow: bool, depth: usize) -> Result<FrontmatterValue, ScalarErr> {
        if depth > MAX_YAML_DEPTH {
            return Err(ScalarErr::Invalid);
        }
        self.ws()?;
        let Some(first) = self.peek() else {
            return Err(ScalarErr::Incomplete);
        };
        if first == '"' || first == '\'' {
            return Ok(FrontmatterValue::Str(self.parse_quoted()?));
        }
        if first == '[' || first == '{' {
            return self.parse_flow_collection(depth);
        }

        let start = self.pos;
        let mut prev_ws = true;
        while let Some(ch) = self.peek() {
            if ch == '\n' || (flow && matches!(ch, ',' | ']' | '}')) {
                break;
            }
            if ch == '#' && (self.pos == start || prev_ws) {
                break;
            }
            if matches!(ch, '\t' | '[' | ']' | '{' | '}') {
                return Err(ScalarErr::Invalid);
            }
            if flow && matches!(ch, ':' | '?') {
                return Err(ScalarErr::Invalid);
            }
            if ch == ':' {
                let next_ch = self.peek_next().unwrap_or(' ');
                if next_ch.is_whitespace() || matches!(next_ch, ',' | ']' | '}') {
                    return Err(ScalarErr::Invalid);
                }
            }
            prev_ws = ch.is_whitespace();
            let _ = self.bump();
        }

        let raw = self.src[start..self.pos].trim();
        if raw.is_empty() {
            return Err(ScalarErr::Invalid);
        }
        if raw.starts_with([',', '!', '&', '*', '|', '>', '@', '`', '%']) {
            return Err(ScalarErr::Invalid);
        }
        if let Some(first_ch) = raw.chars().next()
            && matches!(first_ch, '-' | '?' | ':')
        {
            let second = raw[first_ch.len_utf8()..].chars().next();
            if second.is_none_or(char::is_whitespace) {
                return Err(ScalarErr::Invalid);
            }
        }

        match raw {
            "true" => Ok(FrontmatterValue::Bool(true)),
            "false" => Ok(FrontmatterValue::Bool(false)),
            _ => Ok(FrontmatterValue::Str(raw.to_owned())),
        }
    }
}

fn parse_scalar(text: &str) -> Result<FrontmatterValue, ScalarErr> {
    let mut parser = ScalarParser::new(text);
    let val = parser.parse_value(false, 0)?;
    parser.ws()?;
    if parser.pos != text.len() {
        return Err(ScalarErr::Invalid);
    }
    Ok(val)
}

fn split_mapping_line(text: &str) -> Option<(String, &str)> {
    if text.starts_with('"') || text.starts_with('\'') {
        let mut parser = ScalarParser::new(text);
        let key = parser.parse_quoted().ok()?;
        let rest = parser.rest().trim_start_matches(' ');
        let after_colon = rest.strip_prefix(':')?;
        if !after_colon.is_empty() && !after_colon.starts_with(' ') {
            return None;
        }
        return Some((key, after_colon.trim_start_matches(' ')));
    }

    let colon_idx = text.find(':')?;
    let key = text[..colon_idx].trim_end_matches(' ');
    if !is_valid_plain_key(key) {
        return None;
    }
    let after_colon = &text[colon_idx + 1..];
    if !after_colon.is_empty() && !after_colon.starts_with(' ') {
        return None;
    }
    Some((key.to_owned(), after_colon.trim_start_matches(' ')))
}

fn is_sequence_line(text: &str) -> bool {
    text == "-" || text.starts_with("- ") || text.starts_with("-\t")
}

fn parse_block_scalar_header(header: &str) -> Option<Option<usize>> {
    let bytes = header.as_bytes();
    let &first = bytes.first()?;
    if first != b'|' && first != b'>' {
        return None;
    }
    let tail = &bytes[1..];
    match tail {
        [] => Some(None),
        [b'+' | b'-'] => Some(None),
        [d] if (b'1'..=b'9').contains(d) => Some(Some(usize::from(d - b'0'))),
        [b'+' | b'-', d] | [d, b'+' | b'-'] if (b'1'..=b'9').contains(d) => {
            Some(Some(usize::from(d - b'0')))
        }
        _ => None,
    }
}

fn strip_unquoted_inline_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && (i == 0 || matches!(bytes[i - 1], b' ' | b'\t')) {
            return raw[..i].trim_end_matches([' ', '\t']);
        }
    }
    raw.trim_end_matches([' ', '\t'])
}

struct LineEntry<'a> {
    index: usize,
    indent: usize,
    text: &'a str,
}

fn next_entry<'a>(lines: &'a [String], mut index: usize) -> Option<Result<LineEntry<'a>, ()>> {
    while index < lines.len() {
        let line = lines[index].as_str();
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            index += 1;
            continue;
        }
        let indent = line.bytes().take_while(|&b| b == b' ').count();
        if line.as_bytes().get(indent) == Some(&b'\t') {
            return Some(Err(()));
        }
        return Some(Ok(LineEntry {
            index,
            indent,
            text: &line[indent..],
        }));
    }
    None
}

enum ParsedBlock {
    Mapping(BTreeMap<String, FrontmatterValue>),
    Sequence,
}

fn read_value(
    lines: &mut [String],
    raw: &str,
    index: usize,
    indent: usize,
    depth: usize,
) -> Option<(FrontmatterValue, usize)> {
    let trimmed_start = raw.trim_start_matches([' ', '\t']);
    if trimmed_start.is_empty() || trimmed_start.starts_with('#') {
        if let Some(child_res) = next_entry(lines, index + 1) {
            let child = child_res.ok()?;
            if child.indent > indent {
                let (_, next_idx) = parse_block(lines, child.index, child.indent, depth + 1)?;
                return Some((FrontmatterValue::Opaque, next_idx));
            }
        }
        return Some((FrontmatterValue::Opaque, index + 1));
    }

    if !trimmed_start.starts_with('"')
        && !trimmed_start.starts_with('\'')
        && (trimmed_start.starts_with('|') || trimmed_start.starts_with('>'))
    {
        if raw.contains('\t') {
            return None;
        }
        let header = strip_unquoted_inline_comment(trimmed_start).trim();
        let explicit_indent = parse_block_scalar_header(header)?;
        let mut content_indent = explicit_indent.map(|d| indent + d);
        let mut next = index + 1;
        while next < lines.len() {
            let next_line = lines[next].as_str();
            if next_line.trim().is_empty() {
                next += 1;
                continue;
            }
            let spaces = next_line.bytes().take_while(|&b| b == b' ').count();
            if spaces <= indent {
                break;
            }
            match content_indent {
                None => content_indent = Some(spaces),
                Some(min_indent) if spaces < min_indent => return None,
                Some(_) => {}
            }
            next += 1;
        }
        return Some((FrontmatterValue::Opaque, next));
    }

    let mut text = raw.to_owned();
    let mut next = index + 1;
    loop {
        match parse_scalar(&text) {
            Ok(val) => return Some((val, next)),
            Err(ScalarErr::Invalid) => return None,
            Err(ScalarErr::Incomplete) => {
                if next >= lines.len() {
                    return None;
                }
                text.push('\n');
                text.push_str(&lines[next]);
                next += 1;
            }
        }
    }
}

fn parse_block(
    lines: &mut [String],
    index: usize,
    indent: usize,
    depth: usize,
) -> Option<(ParsedBlock, usize)> {
    if depth > MAX_YAML_DEPTH {
        return None;
    }
    let first_text = lines.get(index)?.get(indent..)?;
    let is_sequence = is_sequence_line(first_text);
    let mut map = BTreeMap::new();
    let mut next = index;

    loop {
        let entry = match next_entry(lines, next) {
            None => {
                let block = if is_sequence {
                    ParsedBlock::Sequence
                } else {
                    ParsedBlock::Mapping(map)
                };
                return Some((block, lines.len()));
            }
            Some(Err(())) => return None,
            Some(Ok(e)) => e,
        };

        if entry.indent < indent {
            let block = if is_sequence {
                ParsedBlock::Sequence
            } else {
                ParsedBlock::Mapping(map)
            };
            return Some((block, entry.index));
        }
        if entry.indent != indent {
            return None;
        }

        let entry_idx = entry.index;
        let entry_text = entry.text.to_owned();
        let entry_is_list = is_sequence_line(&entry_text);
        if entry_is_list != is_sequence {
            return None;
        }

        if is_sequence {
            if entry_text.starts_with("-\t")
                || entry_text[1..].trim_start_matches(' ').starts_with('\t')
            {
                return None;
            }
            let rest = entry_text[1..].trim_start_matches([' ', '\t']);
            if split_mapping_line(rest).is_some() || is_sequence_line(rest) {
                let original = lines[entry_idx].clone();
                let mut synthetic = String::with_capacity(indent + 2 + rest.len());
                for _ in 0..(indent + 2) {
                    synthetic.push(' ');
                }
                synthetic.push_str(rest);
                lines[entry_idx] = synthetic;
                let parsed = parse_block(lines, entry_idx, indent + 2, depth + 1);
                lines[entry_idx] = original;
                let (_, after_idx) = parsed?;
                next = after_idx;
            } else {
                let (_, after_idx) = read_value(lines, rest, entry_idx, indent, depth)?;
                next = after_idx;
            }
        } else {
            let (key, raw_val) = split_mapping_line(&entry_text)?;
            if key == "<<" || map.contains_key(&key) {
                return None;
            }
            let raw_owned = raw_val.to_owned();
            let (val, after_idx) = read_value(lines, &raw_owned, entry_idx, indent, depth)?;
            map.insert(key, val);
            next = after_idx;
        }
    }
}

/// Strictly parses and validates an entire YAML mapping frontmatter document,
/// returning `Some(fields)` ONLY when the complete frontmatter passes
/// validation without errors.
pub(super) fn parse_ownership_frontmatter(
    source: &str,
) -> Option<BTreeMap<String, FrontmatterValue>> {
    if has_disallowed_yaml_chars(source) {
        return None;
    }
    let mut lines: Vec<String> = source
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect();

    let first_idx = match next_entry(&lines, 0) {
        None => return Some(BTreeMap::new()),
        Some(Err(())) => return None,
        Some(Ok(e)) => {
            if e.indent != 0 {
                return None;
            }
            e.index
        }
    };

    let (parsed, next_idx) = parse_block(&mut lines, first_idx, 0, 0)?;
    if next_entry(&lines, next_idx).is_some() {
        return None;
    }
    match parsed {
        ParsedBlock::Mapping(map) => Some(map),
        ParsedBlock::Sequence => None,
    }
}
