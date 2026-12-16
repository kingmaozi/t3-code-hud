use std::collections::HashSet;
use t3_companion::*;

fn configured() -> Result<SessionVault> {
    SessionVault::with_key(
        Config {
            words: ["AURORA-CODE", "ProjectAurora", "内部底价"]
                .map(|s| Word {
                    text: s.into(),
                    any_case: true,
                    whole_word: s.is_ascii(),
                })
                .into(),
            rules: vec![Rule::Prefix {
                prefix: "restricted-".into(),
                action: Action::Block,
            }],
            ..Config::default()
        },
        [7; 32],
    )
}
fn mask(v: &mut SessionVault, input: &str) -> Result<String> {
    match v.redact(input) {
        RedactionOutcome::Masked { text, .. } => Ok(text),
        _ => Err(Error::Blocked),
    }
}
#[test]
fn phase_zero_58_synthetic_vectors() -> Result<()> {
    let raw: Vec<[String; 6]> = serde_json::from_str(include_str!("p07.json"))?;
    // The on-disk fixture carries a harmless `|` joiner inside every
    // synthetic secret-form token so no scanner-shaped literal is stored;
    // removing it restores the exact runtime vectors asserted below.
    let cases: Vec<[String; 6]> = raw
        .into_iter()
        .map(|row| row.map(|field| field.replace('|', "")))
        .collect();
    assert_eq!(cases.len(), 58);
    let mut vault = configured()?;
    for [id, _, input, secret, kind, mode] in cases {
        let out = vault.redact(&input);
        match out {
            RedactionOutcome::Blocked { kinds } => {
                assert_eq!(mode, "blocked", "{id}");
                assert!(kinds.contains(&kind));
            }
            RedactionOutcome::Masked { text, .. } if mode == "unchanged" => {
                assert_eq!(text, input, "{id}")
            }
            RedactionOutcome::Masked { text, .. } => {
                assert_eq!(mode, "redact", "{id}");
                assert!(
                    !text.contains(&secret) && text.contains(&format!("{{{{{kind}_")),
                    "{id}: {text}"
                );
            }
        }
    }
    Ok(())
}
#[test]
fn stable_64_bit_contagion_and_selective_ui() -> Result<()> {
    let mut v = configured()?;
    let mut seen = HashSet::new();
    let base = "sk|-test-example-".replace('|', "");
    for i in 0..500 {
        let raw = format!("{base}{i:04}");
        let token = mask(&mut v, &raw)?;
        assert_eq!(token.len(), "{{API_KEY_}}".len() + 16);
        assert!(seen.insert(token));
    }
    let probe0 = format!("{base}0000");
    let token = mask(&mut v, &probe0)?;
    assert_eq!(token, mask(&mut configured()?, &probe0)?);
    assert_ne!(
        token,
        mask(&mut SessionVault::new(Config::default())?, &probe0)?
    );
    let out = mask(&mut v, "DB_PASS=Synthetic!99 内部底价")?;
    let bare = mask(&mut v, "Synthetic!99")?;
    assert!(!bare.contains("Synthetic") && out.contains(&bare));
    let ui = v.restore_for_ui(&out);
    assert!(ui.contains("内部底价") && !ui.contains("Synthetic"));
    let old = mask(&mut v, "内部底价")?;
    let _ = mask(&mut v, "PASSWORD=内部底价")?;
    assert!(!v.restore_for_ui(&old).contains("内部底价"));
    Ok(())
}
#[test]
fn block_allow_custom_and_media() -> Result<()> {
    let mut v = configured()?;
    let pem = "-----BEGIN |RSA PRIV|ATE KEY-----".replace('|', "");
    for s in [
        "restricted-demo",
        "PROD_ROOT_PASSWORD=synthetic",
        pem.as_str(),
    ] {
        assert!(matches!(v.redact(s), RedactionOutcome::Blocked { .. }));
    }
    for pre in [
        "order",
        "TRACKING",
        "订单号",
        "运单",
        "编号",
        "NO.",
        "ID",
        "order_id",
        "trackingNo",
    ] {
        let s = format!("{pre}: 13912345678");
        assert_eq!(mask(&mut v, &s)?, s);
    }
    for key in [
        "SECRET_KEY",
        "API_KEY",
        "ACCESS_TOKEN",
        "DB_PASS",
        "PASSWORD",
        "APP_PASSWORD",
        "SECRET_KEY_PROD",
        "MY_API_TOKEN",
        "DB_PASS_TEST",
        "apiKey",
    ] {
        let s = format!("{key}=\"fake-{key} text!\"");
        assert!(!mask(&mut v, &s)?.contains("fake-"), "{key}");
    }
    for input in [
        "data:image/png;base64,AAAAxyz",
        "data:application/pdf;base64,AAAAxyz",
        "iVBORw0KGgoAAAAxyz",
        "JVBERi0xAAAAxyz",
        "![x](/private/a/test.png)",
        "/private/a/test.pdf",
    ] {
        let clean = strip_media_payloads(input);
        assert!(
            !clean.contains("AAAAxyz") && !clean.contains("/private/"),
            "{clean}"
        );
    }
    for rules in [
        vec![Rule::Regex {
            pattern: ".*".into(),
            action: Action::Mask,
        }],
        vec![
            Rule::Prefix {
                prefix: "a".into(),
                action: Action::Mask
            };
            33
        ],
    ] {
        assert!(
            SessionVault::new(Config {
                rules,
                ..Config::default()
            })
            .is_err()
        );
    }
    Ok(())
}
#[test]
fn same_turn_leaks_and_repeated_headers() -> Result<()> {
    let mut vault = configured()?;
    let text = mask(&mut vault, "PASSWORD=TestPass!99 repeated TestPass!99")?;
    assert!(!text.contains("TestPass!99"));
    let _ = mask(&mut vault, "Cookie: session=Simple99X; theme=dark")?;
    assert!(!mask(&mut vault, "Simple99X")?.contains("Simple99X"));
    let _ = mask(&mut vault, "PROD_ROOT_PASSWORD=demoFalse").err();
    assert!(!mask(&mut vault, "demoFalse")?.contains("demoFalse"));
    Ok(())
}
#[test]
fn l1_wins_even_when_rules_overlap() -> Result<()> {
    let mut vault = SessionVault::new(Config {
        rules: vec![Rule::Regex {
            pattern: ".+".into(),
            action: Action::Allow,
        }],
        restore_l2: HashSet::from(["PASSWORD".into()]),
        ..Default::default()
    })?;
    let masked = mask(&mut vault, "PASSWORD=overlapExample")?;
    assert!(!vault.restore_for_ui(&masked).contains("overlapExample"));
    assert_eq!(mask(&mut vault, "alice@example.com")?, "alice@example.com");
    Ok(())
}
#[test]
fn mnemonic_24_and_configurable_l2() -> Result<()> {
    let mut vault = SessionVault::new(Config {
        disabled_l2: HashSet::from(["EMAIL".into()]),
        ..Config::default()
    })?;
    assert_eq!(
        mask(&mut vault, "alice@demo.invalid")?,
        "alice@demo.invalid"
    );
    assert!(!mask(&mut vault, &"abandon ".repeat(24))?.contains("abandon"));
    let asia = ["ASIA", "1234567890123456"].concat();
    assert!(!mask(&mut vault, &asia)?.contains("ASIA"));
    Ok(())
}
#[test]
fn media_wrapping_and_secret_overlap() -> Result<()> {
    let scrubbed = strip_media_payloads("data:image/png;base64,QUJD\n  REVG\n  R0g=");
    assert!(!scrubbed.contains("REVG") && !scrubbed.contains("R0g="));
    let mut v = configured()?;
    let probe = "sk|-FaQk1234567890abcdefgh".replace('|', "");
    let masked = mask(&mut v, &probe)?;
    assert!(!masked.contains(&"sk|-Fa".replace('|', "")));
    assert!(masked.contains("{{API_KEY_"));
    Ok(())
}
#[test]
fn media_cannot_swallow_next_secret_header() -> Result<()> {
    let mut v = configured()?;
    let out = mask(
        &mut v,
        "data:image/png;base64,QUJD\nSECRET_KEY=uniqueFakeAlpha",
    )?;
    assert!(!out.contains("uniqueFakeAlpha"));
    let out = mask(&mut v, "const password = \u{60}uniqueFakeBeta\u{60};")?;
    assert!(!out.contains("uniqueFakeBeta"));
    Ok(())
}
