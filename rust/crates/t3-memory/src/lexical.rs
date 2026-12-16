//! FTS5 unicode61-safe terms shared by migrations, writes and queries.
use t3_core::sha256_hex;

fn cjk(c: char) -> bool {
    c.is_alphanumeric()
        && matches!(c as u32, 0x1100..=0x11ff | 0x3040..=0x30ff | 0x3130..=0x318f | 0x31f0..=0x31ff | 0x3400..=0x9fff | 0xac00..=0xd7af |
        0xf900..=0xfaff | 0x20000..=0x323af)
}

fn hash_token(text: &str) -> String {
    format!("x{}", sha256_hex(text.as_bytes()))
}

// Each normalized word must be exactly one unicode61 phrase, independent of
// SQLite's Unicode tables. Escape literal ASCII spellings of encoded terms too.
fn word_token(word: &str) -> String {
    const MAX_BYTES: usize = 1024;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    if word.len() > MAX_BYTES {
        return hash_token(word);
    }
    if word.is_ascii()
        && !(word.starts_with(['u', 'x']) && word[1..].bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return word.to_owned();
    }
    if 1 + word.len() * 2 > MAX_BYTES {
        return hash_token(word);
    }
    let mut token = String::with_capacity(1 + word.len() * 2);
    token.push('u');
    for byte in word.bytes() {
        token.push(char::from(HEX[usize::from(byte >> 4)]));
        token.push(char::from(HEX[usize::from(byte & 15)]));
    }
    token
}

pub(crate) fn terms(text: &str, query: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        if cjk(ch) {
            let mut prev = ch;
            let mut single = true;
            while let Some(next) = chars.next_if(|c| cjk(*c)) {
                if !query {
                    out.push(word_token(prev.encode_utf8(&mut [0; 4])));
                }
                out.push(word_token(&format!("{prev}{next}")));
                prev = next;
                single = false;
            }
            if single || !query {
                out.push(word_token(prev.encode_utf8(&mut [0; 4])));
            }
            continue;
        }
        let mut word = String::from(ch);
        while let Some(next) = chars.next_if(|c| !c.is_whitespace() && !cjk(*c)) {
            word.push(next);
        }
        let word = word.to_lowercase();
        // Preserve the searchable code scope operator in foo::bar. Other
        // punctuation alone has no lexical meaning and leaves vector recall intact.
        let is_word = char::is_alphanumeric;
        if word != "::" && !word.chars().any(is_word) {
            continue;
        }
        if !word.chars().all(is_word) {
            out.push(hash_token(&word));
            if !query && word != "::" {
                for op in word.split(is_word).filter(|op| *op == "::") {
                    out.push(hash_token(op));
                }
            }
        }
        for part in word.split(|c| !is_word(c)).filter(|w| !w.is_empty()) {
            out.push(word_token(part));
        }
    }
    out
}

pub(crate) fn project_token(slug: &str) -> String {
    format!("p{}", sha256_hex(slug.as_bytes()))
}

pub(crate) fn stream(title: &str, body: &str, tags: &str) -> String {
    terms(&format!("{title} {body} {tags}"), false).join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn m0_jamo_and_katakana_extensions_form_cjk_bigrams() {
        for run in ["ᄀᄁᄂ", "ㄱㄲㄳ", "ㇰㇱㇲ"] {
            assert_eq!(super::terms(run, true).len(), 2, "{run}");
            assert_eq!(super::terms(run, false).len(), 5, "{run}");
        }
    }
}
