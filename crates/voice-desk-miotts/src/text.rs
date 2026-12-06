//! Language detection, Japanese TTS text normalization, and `<|s_N|>` speech token parsing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Ja,
    En,
    Auto,
}

#[must_use]
pub fn is_japanese_char(ch: char) -> bool {
    let code = u32::from(ch);
    (0x3040..=0x309F).contains(&code)
        || (0x30A0..=0x30FF).contains(&code)
        || (0x4E00..=0x9FFF).contains(&code)
        || (0x3400..=0x4DBF).contains(&code)
        || (0xF900..=0xFAFF).contains(&code)
}

/// Detects dominant language using the same character-ratio thresholds as upstream `MioTTS`.
#[must_use]
pub fn detect_language(text: &str) -> Language {
    let mut total = 0usize;
    let mut ja_count = 0usize;
    let mut en_count = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() {
            continue;
        }
        total += 1;
        if is_japanese_char(ch) {
            ja_count += 1;
        } else if ch.is_ascii_alphabetic() {
            en_count += 1;
        }
    }
    if total == 0 {
        return Language::Auto;
    }
    if ja_count * 5 >= total {
        return Language::Ja;
    }
    if en_count * 2 >= total {
        return Language::En;
    }
    Language::Auto
}

const HALFWIDTH_KATAKANA: &str = "ｦｧｨｩｪｫｬｭｮｯｰｱｲｳｴｵｶｷｸｹｺｻｼｽｾｿﾀﾁﾂﾃﾄﾅﾆﾇﾈﾉﾊﾋﾌﾍﾎﾏﾐﾑﾒﾓﾔﾕﾖﾗﾘﾙﾚﾛﾜﾝ";
const FULLWIDTH_KATAKANA: &str = "ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン";

fn is_dropped_symbol(ch: char) -> bool {
    matches!(
        ch,
        '\t' | ' '
            | '\u{3000}'
            | ';'
            | '▼'
            | '♀'
            | '♂'
            | '《'
            | '》'
            | '≪'
            | '≫'
            | '\u{e63e}'
            | '①'
            | '②'
            | '③'
            | '④'
            | '⑤'
            | '⑥'
            | '\u{02d7}'
            | '\u{2010}'
            ..='\u{2015}'
                | '\u{2043}'
                | '\u{2212}'
                | '\u{23af}'
                | '\u{23e4}'
                | '\u{2500}'
                | '\u{2501}'
                | '\u{2e3a}'
                | '\u{2e3b}'
    )
}

fn translate_char(ch: char) -> Option<char> {
    if is_dropped_symbol(ch) {
        return None;
    }
    let mapped = match ch {
        '\u{ff5e}' | '\u{301c}' => 'ー',
        '？' => '?',
        '！' => '!',
        '●' | '◯' | '〇' => '○',
        '♥' => '♡',
        '\u{ff21}'..='\u{ff3a}' => {
            char::from_u32(u32::from(ch) - 0xFF21 + u32::from('A')).unwrap_or(ch)
        }
        '\u{ff41}'..='\u{ff5a}' => {
            char::from_u32(u32::from(ch) - 0xFF41 + u32::from('a')).unwrap_or(ch)
        }
        '\u{ff10}'..='\u{ff19}' => {
            char::from_u32(u32::from(ch) - 0xFF10 + u32::from('0')).unwrap_or(ch)
        }
        other => {
            if let Some(idx) = HALFWIDTH_KATAKANA.chars().position(|c| c == other) {
                FULLWIDTH_KATAKANA.chars().nth(idx).unwrap_or(other)
            } else {
                other
            }
        }
    };
    Some(mapped)
}

/// Normalizes Japanese text for `MioTTS` LLM input (matches upstream `miotts_server.text.normalize_text`).
#[must_use]
pub fn normalize_text(text: &str) -> String {
    let without_tag = text.replace("[n]", "");
    let mut out = String::with_capacity(without_tag.len());
    let mut ellipsis_run = 0usize;

    for ch in without_tag.chars() {
        let Some(mapped) = translate_char(ch) else {
            continue;
        };
        if mapped == '…' {
            ellipsis_run += 1;
            if ellipsis_run <= 2 {
                out.push('…');
            }
        } else {
            ellipsis_run = 0;
            out.push(mapped);
        }
    }

    let mut view = out.as_str();
    for (open, close) in [
        ('「', '」'),
        ('『', '』'),
        ('（', '）'),
        ('【', '】'),
        ('(', ')'),
    ] {
        if let Some(inner) = view.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            view = inner;
        }
    }
    view = view.trim_end_matches(['。', '、']);
    view.to_owned()
}

/// Normalizes text only when detected as Japanese (matches `mio_tts_app.py`).
#[must_use]
pub fn preprocess_for_llm(text: &str) -> (Language, String) {
    let lang = detect_language(text);
    let normalized = if lang == Language::Ja {
        normalize_text(text)
    } else {
        text.to_owned()
    };
    (lang, normalized)
}

/// Extracts `<|s_N|>` speech token IDs from LLM output.
pub fn parse_speech_tokens(text: &str) -> Result<Vec<u32>, String> {
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 5 <= bytes.len() {
        if bytes[i..].starts_with(b"<|s_") {
            let num_start = i + 4;
            let mut j = num_start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > num_start && bytes[j..].starts_with(b"|>") {
                if let Ok(token) = text[num_start..j].parse::<u32>() {
                    tokens.push(token);
                }
                i = j + 2;
                continue;
            }
        }
        i += 1;
    }
    if tokens.is_empty() {
        return Err("No speech tokens found in LLM output.".to_owned());
    }
    Ok(tokens)
}

/// Formats speech token IDs back into `<|s_N|>` notation.
#[must_use]
pub fn tokens_to_str(tokens: &[u32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(tokens.len() * 10);
    for token in tokens {
        let _ = write!(out, "<|s_{token}|>");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_detection_matches_upstream_thresholds() {
        assert_eq!(detect_language(""), Language::Auto, "empty is auto");
        assert_eq!(
            detect_language("   \t\n"),
            Language::Auto,
            "whitespace is auto"
        );
        assert_eq!(
            detect_language("こんにちは世界"),
            Language::Ja,
            "japanese text"
        );
        assert_eq!(
            detect_language("Hello world, this is English."),
            Language::En,
            "english text"
        );
        assert_eq!(
            detect_language("AIとRustのテスト"),
            Language::Ja,
            "mixed text with >=20% japanese is ja"
        );
        assert_eq!(
            detect_language("123456!"),
            Language::Auto,
            "digits only is auto"
        );
    }

    #[test]
    fn normalize_text_matches_upstream_rules() {
        assert_eq!(
            normalize_text("「こんにちは、　テスト！？　ＡＢＣ１２３[n]\t」"),
            "こんにちは、テスト!?ABC123",
            "strips brackets, whitespace, [n], and normalizes fullwidth ASCII"
        );
        assert_eq!(
            normalize_text("ｱｲｳｴｵ〜♥●◯〇………。、"),
            "アイウエオ ー♡○○○……".replace(' ', ""),
            "converts halfwidth katakana, tilde, heart, circles, ellipsis, and trailing punctuation"
        );
        assert_eq!(
            normalize_text("『（テスト—―−①②）』"),
            "テスト",
            "strips nested brackets in order and drops dashes and circled digits"
        );
        assert_eq!(
            normalize_text("こんにちは。、"),
            "こんにちは",
            "strips trailing Japanese punctuation"
        );
        assert_eq!(
            normalize_text("(hello world)"),
            "helloworld",
            "removes spaces and outer ASCII parens"
        );
    }

    #[test]
    fn preprocess_for_llm_preserves_english_spaces() {
        let (lang, out) = preprocess_for_llm("Hello, world!");
        assert_eq!(lang, Language::En, "english detected");
        assert_eq!(out, "Hello, world!", "english text is untouched");

        let (lang, out) = preprocess_for_llm("「おはよう。」");
        assert_eq!(lang, Language::Ja, "japanese detected");
        assert_eq!(out, "おはよう", "japanese text is normalized");
    }

    #[test]
    fn parse_speech_tokens_extracts_all_valid_tokens() {
        let raw = "prefix <|s_0|><|s_42|> noise <|s_12799|> <|s_bad|> <|s_|> <|s_7|>";
        assert_eq!(
            parse_speech_tokens(raw),
            Ok(vec![0, 42, 12799, 7]),
            "extracts numeric speech tokens ignoring malformed tags"
        );
        assert_eq!(
            tokens_to_str(&[0, 42, 12799]),
            "<|s_0|><|s_42|><|s_12799|>",
            "formats tokens back"
        );
        assert!(
            parse_speech_tokens("no tokens here").is_err(),
            "errors when no tokens found"
        );
    }
}
