use super::{LANGUAGES, tr};
use std::{fs, path::Path};

#[test]
fn ui_copy_and_locale_tables_exclude_product_names() {
    let check = |source: &str, text: &str| {
        let lower = text.to_ascii_lowercase();
        // "Word" also names a unit of text. Match it in product and file-format contexts.
        let banned = ["indesign", "powerpoint", "photoshop", "microsoft word", "ms word", "word/rtf", "word document", "word file"];
        assert!(!banned.iter().any(|name| lower.contains(*name)), "{source}: {text:?}");
    };
    for (file, mut source) in [
        ("dialogs.rs", include_str!("../dialogs.rs")),
        ("menus/ui_commands.rs", include_str!("../menus/ui_commands.rs")),
        ("object_panels.rs", include_str!("../panels/properties/object_panels.rs")),
    ] {
        while let Some(token) = next_token(&mut source) {
            // The contour value is a serialized identifier.
            if (token.starts_with('"') || raw_string(token).is_some()) && token != r#""photoshopPath""# {
                check(file, token);
            }
        }
    }
    check("shortcut import format", crate::shortcuts_dialog::INDESIGN_FORMAT.label);
    for &(key, values) in super::TABLE {
        check("shared locale table", key);
        for text in values {
            check("shared locale table", text);
        }
    }
    for (lang, entries) in [
        ("ar", super::ar::TABLE),
        ("cs", super::cs::TABLE),
        ("de", super::de::TABLE),
        ("fr", super::fr::TABLE),
        ("hu", super::hu::TABLE),
        ("it", super::it::TABLE),
        ("ja", super::ja::TABLE),
        ("ka", super::ka::TABLE),
        ("pl", super::pl::TABLE),
        ("pt-br", super::pt_br::TABLE),
        ("ru", super::ru::TABLE),
        ("sv", super::sv::TABLE),
        ("uk", super::uk::TABLE),
    ] {
        for &(key, text) in entries {
            check(lang, key);
            check(lang, text);
        }
    }
}

#[test]
fn every_tr_literal_has_a_catalog_entry() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut missing = Vec::new();
    check_sources(&src, &src, &mut missing);
    missing.sort_unstable();
    assert!(missing.is_empty(), "Missing tr keys:\n{}", missing.join("\n"));
}

fn check_sources(root: &Path, dir: &Path, missing: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() && path != root.join("i18n") {
            check_sources(root, &path, missing);
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            let stem = path.file_stem().unwrap().to_str().unwrap();
            if stem == "tests" || stem.ends_with("_tests") {
                continue;
            }
            let source = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            for (offset, key) in tr_literals(&source) {
                // A translation can intentionally have the same spelling as the English key.
                // Fallback returns the input slice, whereas a catalog entry borrows static text.
                if LANGUAGES.iter().all(|(lang, _)| std::ptr::eq(tr(lang, &key), key.as_str())) {
                    let line = source[..offset].bytes().filter(|&byte| byte == b'\n').count() + 1;
                    missing.push(format!("{}:{line}: {key:?}", path.strip_prefix(root).unwrap().display()));
                }
            }
        }
    }
}

fn tr_literals(source: &str) -> Vec<(usize, String)> {
    let mut tail = source;
    let tokens: Vec<_> = std::iter::from_fn(|| {
        let token = next_token(&mut tail)?;
        Some((source.len() - tail.len() - token.len(), token))
    })
    .collect();
    let mut keys = Vec::new();
    let mut index = 0;
    while let Some(&(offset, token)) = tokens.get(index) {
        index += 1;
        // Ignore inline test modules, which may exercise intentional English fallbacks.
        let following = &tokens[index..];
        if token == "#" && following.iter().map(|&(_, text)| text).take(7).eq(["[", "cfg", "(", "test", ")", "]", "mod"])
            && following.get(8).is_some_and(|&(_, text)| text == "{")
        {
            index += 9;
            let mut depth = 1;
            for &(_, text) in &tokens[index..] {
                index += 1;
                depth += match text {
                    "{" => 1,
                    "}" => -1,
                    _ => 0,
                };
                if depth == 0 {
                    break;
                }
            }
            continue;
        }
        if token == "tr" && following.first().is_some_and(|&(_, text)| text == "(")
            && let Some(literal) = literal_key_argument(&following[1..])
        {
            keys.push((offset, string_value(literal)));
        }
    }
    keys
}

// Both tr(lang, "Key") and the common local closure tr("Key") occur in the UI.
fn literal_key_argument<'a>(tokens: &[(usize, &'a str)]) -> Option<&'a str> {
    let mut start = 0;
    let mut depth = 0;
    let mut first = None;
    for (index, &(_, token)) in tokens.iter().enumerate() {
        match token {
            "(" | "[" | "{" => depth += 1,
            "," | ")" if depth == 0 => {
                let literal = match &tokens[start..index] {
                    [(_, text)] if text.starts_with('"') || raw_string(text).is_some() => Some(*text),
                    _ => None,
                };
                if start != 0 || token == ")" {
                    return if start == index { first } else { literal };
                }
                first = literal;
                start = index + 1;
            }
            ")" | "]" | "}" => depth -= 1,
            _ => {}
        }
    }
    None
}

fn next_token<'a>(tail: &mut &'a str) -> Option<&'a str> {
    loop {
        *tail = tail.trim_start();
        if let Some(comment) = tail.strip_prefix("//") {
            *tail = comment.find('\n').map_or("", |end| &comment[end..]);
        } else if let Some(mut comment) = tail.strip_prefix("/*") {
            let mut depth = 1;
            while depth != 0 {
                let index = comment.find(['/', '*'])?;
                comment = &comment[index..];
                if comment.starts_with("/*") {
                    depth += 1;
                    comment = &comment[2..];
                } else if comment.starts_with("*/") {
                    depth -= 1;
                    comment = &comment[2..];
                } else {
                    comment = &comment[1..];
                }
            }
            *tail = comment;
        } else {
            break;
        }
    }
    let first = tail.chars().next()?;
    let len = if let Some((_, len)) = raw_string(tail) {
        len
    } else if let Some((_, len)) = tail.strip_prefix(['b', 'c']).and_then(raw_string) {
        len + 1
    } else if first == '"' || tail.starts_with("'\\") {
        let mut chars = tail.char_indices().skip(1);
        loop {
            let (offset, ch) = chars.next()?;
            if ch == first {
                break offset + 1;
            }
            if ch == '\\' {
                chars.next()?;
            }
        }
    } else if first == '\''
        && let Some(ch) = tail[1..].chars().next()
        && tail[1 + ch.len_utf8()..].starts_with('\'')
    {
        2 + ch.len_utf8()
    } else if first.is_alphanumeric() || first == '_' {
        tail.find(|ch: char| !ch.is_alphanumeric() && ch != '_').unwrap_or(tail.len())
    } else {
        first.len_utf8()
    };
    let (token, rest) = (*tail).split_at(len);
    *tail = rest;
    Some(token)
}

fn raw_string(source: &str) -> Option<(&str, usize)> {
    let prefix = source.strip_prefix('r')?;
    let hashes = prefix.bytes().take_while(|&byte| byte == b'#').count();
    let body = prefix[hashes..].strip_prefix('"')?;
    let end = body.find(&format!("\"{}", &prefix[..hashes]))?;
    Some((&body[..end], end + 3 + 2 * hashes))
}

fn string_value(literal: &str) -> String {
    if let Some((value, _)) = raw_string(literal) {
        return value.to_owned();
    }
    let mut chars = literal[1..literal.len() - 1].chars().peekable();
    let mut value = String::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            value.push(ch);
            continue;
        }
        value.push(match chars.next().unwrap() {
            '\n' => {
                while chars.next_if(|ch| ch.is_ascii_whitespace()).is_some() {}
                continue;
            }
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            ch @ ('\\' | '"' | '\'') => ch,
            'x' => {
                let hex: String = chars.by_ref().take(2).collect();
                char::from(u8::from_str_radix(&hex, 16).unwrap())
            }
            'u' => {
                assert_eq!(chars.next(), Some('{'));
                let hex: String = chars.by_ref().take_while(|&ch| ch != '}').filter(|&ch| ch != '_').collect();
                char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap()
            }
            ch => panic!("unexpected escape {ch:?} in {literal}"),
        });
    }
    value
}

#[test]
fn finds_direct_and_local_tr_literals() {
    let source = r##"
        // tr("comment")
        /* tr("block comment") /* nested */ */
        let example = r#"tr("string contents")"#;
        let bytes = br#"some " tr("byte string contents")"#;
        let _ = tr("de", &dynamic_key);
        let _ = tr("Closure",);
        let _ = crate::i18n::tr(
            language(ui, prefs), /* key */ "Saving\u{2026}",
        );
        let _ = tr(lang, r#"With "quotes""#);
        #[cfg(test)]
        mod tests { fn fallback() { tr("Untranslated test fixture"); } }
    "##;
    let keys: Vec<_> = tr_literals(source).into_iter().map(|(_, key)| key).collect();
    assert_eq!(keys, ["Closure", "Saving…", "With \"quotes\""]);
}
