//! Built-in detectors. Group 1, when present, isolates the sensitive value.
use super::*;
use std::sync::OnceLock;

pub(super) fn regex(pattern: &str) -> Result<Regex> {
    RegexBuilder::new(pattern)
        .size_limit(2 << 20)
        .build()
        .map_err(|_| Error::Rule)
}
pub(super) struct Patterns {
    pub detectors: Vec<(&'static str, Regex)>,
    pub order: Regex,
    pub media: Regex,
    pub file: Regex,
    pub placeholder: Regex,
}
pub(super) fn patterns() -> Result<&'static Patterns> {
    static SET: OnceLock<Patterns> = OnceLock::new();
    if let Some(p) = SET.get() {
        return Ok(p);
    }
    let mut detectors = Vec::new();
    for (kind, re) in [
        ("PRIVATE_KEY", r"(?i)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----"),
        ("ROOT_PASSWORD", r#"(?i)PROD_ROOT_PASSWORD["']?\s*[:=]"#),
        (
            "API_KEY",
            r"(?:sk-(?:ant-|proj-)?|gh[pousr]_|github_pat_|xox[baprs]-|[sr]k_(?:live|test)_|AIza|glpat-)[a-zA-Z0-9_.\-]{8,}",
        ),
        ("AWS_ACCESS_KEY", r"(?:AKIA|ASIA)[A-Z0-9]{16}"),
        ("JWT", r"eyJ[\w-]+\.[\w-]+\.[\w-]+"),
        (
            "DB_PASSWORD",
            r#"(?i)(?:postgres(?:ql)?|mysql|redis[s]?|mongodb(?:\+srv)?)://[^:\s/@]*:([^\s/"']+)@"#,
        ),
        ("TOKEN", r"(?i)Bearer[ \t]+([a-z0-9._~+/=-]+)"),
        (
            "COOKIE",
            r#"(?i)(?:set-)?cookie["']?[ \t]*:[ \t]*([^\r\n]+)"#,
        ),
        (
            "ASSIGN",
            r#"(?i)(?:[a-z0-9]+[_-])*(?:pass(?:word|wd)?|db[_-]?pass|secret(?:[_-]?key)?|api[_-]?key|(?:access|refresh|auth|api)?[_-]?token|client[_-]?secret|private[_-]?key)(?:[_-][a-z0-9]+)*["']?[ \t]*[:=][ \t]*(?:"((?:\\.|[^"\\])+)"|'((?:\\.|[^'\\])+)'|\x60((?:\\.|[^\x60\\])+)\x60|([^\s,;'"\x60}]+))"#,
        ),
        (
            "MNEMONIC",
            r"(?i)\b[a-z]{3,8}(?:[ \t\r\n]+[a-z]{3,8}\b){11,23}",
        ),
        ("EMAIL", r"(?i)[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}"),
        ("ID_CARD", r"[0-9]{17}[0-9Xx]"),
        ("BANK_CARD", r"[0-9]{16,19}"),
        ("PHONE", r"1[3-9][0-9]{9}"),
        (
            "PRIVATE_IP",
            r"(?:10\.[0-9]{1,3}|192\.168|172\.(?:1[6-9]|2[0-9]|3[01]))\.[0-9]{1,3}\.[0-9]{1,3}",
        ),
        (
            "PERSON_NAME",
            r"(?:[赵钱孙李周吴郑王冯陈褚卫蒋沈韩杨朱秦许何吕张曹林黄刘马胡郭徐高罗梁宋谢唐董萧程邓彭曾肖田蔡潘袁于杜叶苏卢丁魏姜][\p{Han}]{0,2}?(?:先生|女士|小姐|老师|经理|总监|总|同学|工)|张伟|李娜|王强|王芳|刘洋|王小明|张三|李四|王五)",
        ),
        (
            "PERSON_NAME",
            r"(?:姓名[:： ]*|我叫|联系人[:： ]*)([\p{Han}]{2,4})",
        ),
    ] {
        detectors.push((kind, regex(re)?));
    }
    let p = Patterns {
        detectors,
        order: regex(
            r"(?i)(?:(?:order|tracking)(?:[ _-]?(?:id|no|number))?|单号|运单|编号|订单|工单|(?:^|[^a-z])(?:no|id))[\s#.:：=_-]*$",
        )?,
        media: regex(
            r"(?i)(?:data:(?:image/[-+.a-z0-9]+|application/pdf)(?:;[^,\s]*)?;base64,\s*|/9j/|\b(?:iVBORw0KGgo|R0lGOD|UklGR|JVBERi0|Qk[0-9A-Za-z]{8}|PHN2Zy))[a-z0-9+/=_-]*(?m:[\r\n]+[ \t]*[a-z0-9+/]{2,}={0,2}[ \t]*\r?$)*",
        )?,
        file: regex(
            r#"(?i)(?:[a-z]:)?(?:[/\\]|\.{1,2}/|~/)(?:[^\s()<>"/\\]+[/\\])*([^\s()<>"/\\]+\.(?:png|jpg|jpeg|gif|webp|pdf|bmp|heic|svg))\b"#,
        )?,
        placeholder: regex(r"\{\{[A-Z_]+_[a-f0-9]{16}\}\}")?,
    };
    Ok(SET.get_or_init(|| p))
}
pub(super) fn luhn(raw: &str) -> bool {
    let sum: u32 = raw
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let mut d = u32::from(b - b'0');
            if i % 2 == 1 {
                d *= 2;
                if d > 9 {
                    d -= 9
                }
            }
            d
        })
        .sum();
    sum.is_multiple_of(10)
}
