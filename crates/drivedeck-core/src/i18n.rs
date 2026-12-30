include!(concat!(env!("OUT_DIR"), "/translations.rs"));

/// The language to speak: as the environment says when it's first asked (it's asked for every text).
pub fn language() -> &'static str {
    static LANGUAGE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    LANGUAGE.get_or_init(|| {
        let values = [
            std::env::var("LANGUAGE").ok(),
            std::env::var("LC_ALL").ok(),
            std::env::var("LC_MESSAGES").ok(),
            std::env::var("LANG").ok(),
        ];
        #[cfg(windows)]
        if values.iter().flatten().all(|v| v.is_empty()) {
            return language_from_windows(&windows_languages());
        }
        language_from_values(values.iter().filter_map(Option::as_deref))
    })
}

/// The languages Windows itself is shown in, the wanted one first ("de-CH").
#[cfg(windows)]
fn windows_languages() -> Vec<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut n, mut long) = (0u32, 0u32);
    // SAFETY: with no buffer it only says how long the list is
    let ok = unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, std::ptr::null_mut(), &mut long)
    };
    let mut list = vec![0u16; long as usize];
    // SAFETY: the buffer is as long as it's said to be
    if ok == 0
        || unsafe {
            GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, list.as_mut_ptr(), &mut long)
        } == 0
    {
        return Vec::new();
    }
    // (each ends in a zero)
    list.split(|c| *c == 0)
        .filter(|l| !l.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// Windows names Chinese by its letters too ("zh-Hans-CN"), or by them alone.
#[cfg(any(windows, test))]
fn language_from_windows(names: &[String]) -> &'static str {
    let as_here = names.iter().map(|n| {
        let mut parts = n.split('-');
        let simple = parts.next() == Some("zh") && parts.any(|p| ["Hans", "CN", "SG"].contains(&p));
        match simple {
            true => "zh_CN",
            false => n.as_str(),
        }
    });
    language_from_values(as_here)
}

fn language_from_values<'a>(values: impl IntoIterator<Item = &'a str>) -> &'static str {
    for value in values {
        for preference in value.split(':') {
            let locale = preference.split(['.', '@']).next().unwrap_or_default();
            let mut candidate = locale.replace('-', "_");
            loop {
                // English is the source text: wanted first, it beats any translation after it
                if candidate == "en" || candidate == "C" || candidate == "POSIX" {
                    return "en";
                }
                if AVAILABLE_LANGUAGES.contains(&candidate.as_str()) {
                    return AVAILABLE_LANGUAGES
                        .iter()
                        .copied()
                        .find(|language| *language == candidate)
                        .unwrap_or("en");
                }
                let Some(separator) = candidate.rfind('_') else {
                    break;
                };
                candidate.truncate(separator);
            }
        }
    }
    "en"
}

/// Another program's own texts (DriveDeck Photos), looked in before this crate's: its .po files,
/// by language. Only the wanted language's is read, once.
pub fn also_from(catalogs: &'static [(&'static str, &'static str)]) {
    let language = language();
    let Some((_, text)) = catalogs.iter().find(|(l, _)| *l == language) else {
        return;
    };
    let _ = ALSO.set(Also::read(language, text));
}

static ALSO: std::sync::OnceLock<Also> = std::sync::OnceLock::new();

struct Also {
    language: &'static str,
    messages: std::collections::HashMap<String, String>,
    plurals: std::collections::HashMap<String, Vec<String>>,
}

impl Also {
    fn read(language: &'static str, text: &str) -> Self {
        let (mut messages, mut plurals) = (
            std::collections::HashMap::new(),
            std::collections::HashMap::new(),
        );
        // (its own tests make sure it can be read; without it everything is in English)
        for entry in po::parse(text).unwrap_or_default() {
            if entry.fuzzy {
                continue;
            }
            if let Some(t) = entry.translation.filter(|t| !t.is_empty()) {
                messages.insert(entry.id, t);
            } else if !entry.plural_translations.is_empty()
                && entry.plural_translations.iter().all(|(_, t)| !t.is_empty())
            {
                let mut forms = entry.plural_translations;
                forms.sort_by_key(|(i, _)| *i);
                plurals.insert(entry.id, forms.into_iter().map(|(_, t)| t).collect());
            }
        }
        Self {
            language,
            messages,
            plurals,
        }
    }
}

fn also(language: &str) -> Option<&'static Also> {
    ALSO.get().filter(|a| a.language == language)
}

pub fn translate(message: &str) -> &str {
    translate_into(language(), message)
}

fn translate_into<'a>(language: &str, message: &'a str) -> &'a str {
    // (a catalog keeps its own header under the empty text: that's never what was asked for)
    if message.is_empty() {
        return message;
    }
    also(language)
        .and_then(|a| a.messages.get(message).map(String::as_str))
        .or_else(|| lookup(language, message))
        .unwrap_or(message)
}

pub fn translate_plural(singular: &str, plural: &str, count: i64) -> String {
    let language = language();
    let i = plural_index(language, count);
    also(language)
        .and_then(|a| a.plurals.get(singular))
        .and_then(|forms| forms.get(i).or(forms.last()).map(String::as_str))
        .or_else(|| {
            let forms = lookup_plural_forms(language, singular)?;
            forms.get(i).or(forms.last()).copied()
        })
        .unwrap_or(if count == 1 { singular } else { plural })
        .replace("{n}", &count.to_string())
}

/// Which msgstr[n] a count takes, by each language's own rule (the Plural-Forms the .po
/// headers must state: GNU gettext's standard ones)
fn plural_index(language: &str, n: i64) -> usize {
    let n = n.unsigned_abs();
    let (n10, n100) = (n % 10, n % 100);
    let few = (2..=4).contains(&n10) && !(12..=14).contains(&n100);
    match language.split('_').next().unwrap_or_default() {
        // one form for every count
        "ja" | "zh" | "ko" => 0,
        // 0 counts as one
        "fr" => usize::from(n > 1),
        "pt" if language == "pt_BR" => usize::from(n > 1),
        "pl" => {
            if n == 1 {
                0
            } else if few {
                1
            } else {
                2
            }
        }
        "ru" | "uk" => {
            if n10 == 1 && n100 != 11 {
                0
            } else if few {
                1
            } else {
                2
            }
        }
        "cs" => match n {
            1 => 0,
            2..=4 => 1,
            _ => 2,
        },
        // de, es, it, nl, sv, tr, pt and English
        _ => usize::from(n != 1),
    }
}

pub fn format_plural(
    singular: &str,
    plural: &str,
    count: i64,
    values: &[&dyn std::fmt::Display],
) -> String {
    format(&translate_plural(singular, plural, count), values)
}

pub fn format(message: &str, values: &[&dyn std::fmt::Display]) -> String {
    let template = translate(message);
    let mut output = String::new();
    let mut chars = template.chars().peekable();
    let mut next_value = 0;
    while let Some(character) = chars.next() {
        if character == '{' {
            if chars.peek() == Some(&'{') {
                chars.next();
                output.push('{');
                continue;
            }
            let mut field = String::new();
            while chars.peek().is_some_and(|c| *c != '}') {
                field.push(chars.next().unwrap());
            }
            if chars.peek() == Some(&'}') {
                chars.next();
                let index = if field.is_empty() {
                    let index = next_value;
                    next_value += 1;
                    Some(index)
                } else {
                    field.parse::<usize>().ok()
                };
                if let Some(value) = index.and_then(|index| values.get(index)) {
                    output.push_str(&value.to_string());
                } else {
                    output.push('{');
                    output.push_str(&field);
                    output.push('}');
                }
                continue;
            }
            output.push('{');
            output.push_str(&field);
            continue;
        }
        if character == '}' && chars.peek() == Some(&'}') {
            chars.next();
            output.push('}');
            continue;
        }
        output.push(character);
    }
    output
}

#[macro_export]
macro_rules! tr {
    ($singular:literal | $plural:literal % $count:expr, $($value:expr),+ $(,)?) => {
        $crate::i18n::format_plural(
            $singular,
            $plural,
            $count as i64,
            &[$(&$value as &dyn std::fmt::Display),*],
        )
    };
    ($singular:literal | $plural:literal % $count:expr) => {
        $crate::i18n::translate_plural($singular, $plural, $count as i64)
    };
    ($message:literal, $($value:expr),+ $(,)?) => {
        $crate::i18n::format($message, &[$(&$value as &dyn std::fmt::Display),*])
    };
    // always an owned String, like the forms with values, so the three can share a match
    ($message:literal) => {
        $crate::i18n::translate($message).to_string()
    };
    ($message:expr) => {
        $crate::i18n::translate(&$message).to_string()
    };
}

#[path = "../../../build_support/po.rs"]
pub mod po;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// How many msgstr[n] forms a language needs (matches plural_index)
    fn nplurals(language: &str) -> usize {
        match language.split('_').next().unwrap_or_default() {
            "ja" | "zh" | "ko" => 1,
            "ru" | "uk" | "pl" | "cs" => 3,
            _ => 2,
        }
    }

    /// A plural form's placeholders other than {n}: a form may show the count or leave it out
    /// ("1 Datei"), so {n} isn't compared; every other one must be there.
    fn plural_placeholders(text: &str) -> Vec<String> {
        placeholders(text)
            .into_iter()
            .filter(|p| p != "n")
            .collect()
    }

    fn placeholders(text: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('}') else {
                break;
            };
            let placeholder = &after_open[..close];
            if !placeholder.is_empty() || rest.as_bytes().get(open + 1) == Some(&b'}') {
                found.push(placeholder.to_string());
            }
            rest = &after_open[close + 1..];
        }
        found.sort();
        found
    }

    /// Problems in every shipped catalog. A string still untranslated (empty) is only a problem
    /// when `complete` is asked for: until a translation round is finished it shows in English.
    fn catalog_problems(complete: bool) -> Vec<String> {
        let mut all = Vec::new();
        assert_eq!(
            AVAILABLE_LANGUAGES,
            [
                "cs", "de", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt_BR", "ru", "sv", "tr",
                "uk", "zh_CN"
            ]
        );
        let root = &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let sources =
            po::parse(&std::fs::read_to_string(root.join("po/drivedeck.pot")).unwrap()).unwrap();
        for language in AVAILABLE_LANGUAGES {
            let path = root
                .join("po")
                .join(language)
                .join("LC_MESSAGES/drivedeck.po");
            let catalog = po::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
            let translations: BTreeMap<_, _> = catalog
                .iter()
                .map(|entry| (entry.id.as_str(), entry))
                .collect();
            let mut problems = Vec::new();
            for source in sources.iter().filter(|entry| !entry.id.is_empty()) {
                let Some(translation) = translations.get(source.id.as_str()) else {
                    problems.push(format!("missing {:?}", source.id));
                    continue;
                };
                let untranslated = translation.translation.as_deref().is_none_or(str::is_empty)
                    && translation
                        .plural_translations
                        .iter()
                        .all(|(_, form)| form.is_empty());
                if untranslated && !complete {
                    continue;
                }
                if complete && translation.fuzzy {
                    // the build leaves fuzzy entries out, so they show in English
                    problems.push(format!("fuzzy (needs checking) {:?}", source.id));
                }
                if let Some(plural) = source.plural.as_deref() {
                    if translation.plural_translations.len() < nplurals(language) {
                        problems.push(format!("plural forms missing for {:?}", source.id));
                    }
                    for (index, translated) in &translation.plural_translations {
                        let source_form = if *index == 0 { &source.id } else { plural };
                        if translated.is_empty()
                            || plural_placeholders(source_form) != plural_placeholders(translated)
                        {
                            problems.push(format!(
                                "placeholder mismatch in plural form {index} for {:?}",
                                source.id
                            ));
                        }
                    }
                } else {
                    match translation.translation.as_deref() {
                        Some(translated)
                            if !translated.is_empty()
                                && placeholders(&source.id) == placeholders(translated) => {}
                        Some(_) => {
                            problems.push(format!("placeholder mismatch for {:?}", source.id))
                        }
                        _ => problems.push(format!("no translation for {:?}", source.id)),
                    }
                }
            }
            if !problems.is_empty() {
                all.push(format!(
                    "{language} catalog problems:\n{}",
                    problems.join("\n")
                ));
            }
        }
        all
    }

    #[test]
    fn another_programs_texts_are_read() {
        let a = Also::read(
            "de",
            "msgid \"Moments\"\nmsgstr \"Momente\"\n\n#, fuzzy\nmsgid \"Map\"\nmsgstr \"?\"\n\nmsgid \"Bin\"\nmsgstr \"\"\n\nmsgid \"{n} photo\"\nmsgid_plural \"{n} photos\"\nmsgstr[0] \"{n} Foto\"\nmsgstr[1] \"{n} Fotos\"\n",
        );
        assert_eq!(a.messages.len(), 1, "not the unsure one, nor the empty one");
        assert_eq!(a.messages["Moments"], "Momente");
        assert_eq!(a.plurals["{n} photo"], ["{n} Foto", "{n} Fotos"]);
    }

    #[test]
    fn translations_keep_their_placeholders() {
        let problems = catalog_problems(false);
        assert!(problems.is_empty(), "{}", problems.join("\n\n"));
    }

    // New or changed text is translated into every shipped language in the same change, so a
    // release never shows some of it in English.
    #[test]
    fn every_language_is_complete() {
        let problems = catalog_problems(true);
        assert!(problems.is_empty(), "{}", problems.join("\n\n"));
    }

    /// Literal strings passed to `tr!` (Rust) or `@tr` (Slint). Test modules are skipped the way
    /// scripts/extract-rust-translations.py skips them: rustfmt ends a top-level module at the
    /// first line that is just `}`.
    fn literal_tr_calls(source: &str, call: &str) -> Vec<String> {
        let mut kept = String::new();
        let mut lines = source.lines().peekable();
        while let Some(line) = lines.next() {
            if line.trim() == "#[cfg(test)]" {
                while lines
                    .peek()
                    .is_some_and(|l| l.trim_start().starts_with("#["))
                {
                    lines.next();
                }
                let item = lines.peek().copied().unwrap_or_default().trim_start();
                let item = item.strip_prefix("pub ").unwrap_or(item);
                if item.starts_with("mod ") && item.trim_end().ends_with('{') {
                    for l in lines.by_ref() {
                        if l == "}" {
                            break;
                        }
                    }
                    continue;
                }
            }
            kept.push_str(line);
            kept.push('\n');
        }
        let mut found = Vec::new();
        let mut rest = kept.as_str();
        while let Some(at) = rest.find(call) {
            let before = rest[..at].chars().next_back();
            rest = &rest[at + call.len()..];
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let Some(text) = rest.trim_start().strip_prefix('"') else {
                continue;
            };
            let mut value = String::new();
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => match chars.next() {
                        Some('n') => value.push('\n'),
                        Some('t') => value.push('\t'),
                        Some('0') => value.push('\0'),
                        Some('u') => {
                            let code: String =
                                chars.by_ref().skip(1).take_while(|&c| c != '}').collect();
                            value.extend(
                                u32::from_str_radix(&code, 16).ok().and_then(char::from_u32),
                            );
                        }
                        Some('\n') => {
                            let skipped: String =
                                chars.clone().take_while(|c| c.is_whitespace()).collect();
                            for _ in skipped.chars() {
                                chars.next();
                            }
                        }
                        Some(other) => value.push(other),
                        None => break,
                    },
                    c => value.push(c),
                }
            }
            found.push(value);
        }
        found
    }

    #[test]
    fn the_catalog_has_every_translatable_string() {
        let root = &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let catalog =
            po::parse(&std::fs::read_to_string(root.join("po/drivedeck.pot")).unwrap()).unwrap();
        let known: std::collections::BTreeSet<_> =
            catalog.iter().map(|entry| entry.id.as_str()).collect();
        let mut sources = vec![(root.join("ui/app.slint"), "@tr(")];
        let mut dirs = vec![root.join("src"), root.join("crates/drivedeck-core/src")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    sources.push((path, "tr!("));
                }
            }
        }
        let mut missing = Vec::new();
        let mut seen = 0;
        for (path, call) in sources {
            for text in literal_tr_calls(&std::fs::read_to_string(&path).unwrap(), call) {
                seen += 1;
                if !known.contains(text.as_str()) {
                    missing.push(format!("{}: {text:?}", path.display()));
                }
            }
        }
        assert!(
            seen > 500,
            "only {seen} strings found: is the scan still working?"
        );
        assert!(
            missing.is_empty(),
            "not in po/drivedeck.pot (run scripts/update-translations.sh):\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn literal_tr_calls_skip_tests_but_not_what_follows_them() {
        let source = "fn a() { tr!(\"One\") }\n#[cfg(test)]\nmod tests {\n    fn t() { tr!(\"Test\") }\n}\nfn b() { tr!(\n    \"Two \\\"quoted\\\"\" ) ; xtr!(\"No\") }\n";
        assert_eq!(literal_tr_calls(source, "tr!("), ["One", "Two \"quoted\""]);
    }

    #[test]
    fn language_selection_uses_environment_precedence_and_locale_fallback() {
        assert_eq!(language_from_values(["ar_EG.UTF-8", "de_DE.UTF-8"]), "de");
        assert_eq!(language_from_values(["fr_FR.UTF-8", "de_DE.UTF-8"]), "fr");
        assert_eq!(language_from_values(["pt_PT", "de"]), "de");
        assert_eq!(language_from_values(["de_DE@euro"]), "de");
        assert_eq!(language_from_values(["ar_EG", "en_US"]), "en");
    }

    #[test]
    fn english_messages_fall_back_to_the_source_text() {
        assert_eq!(translate("untranslated source"), "untranslated source");
    }

    #[test]
    fn generated_german_lookup_includes_plural_forms() {
        assert_eq!(lookup("de", "Accounts"), Some("Konten"));
        assert_eq!(
            lookup_plural_forms("de", "1 account needs attention").map(|f| f[1]),
            Some("{n} Konten benötigen Aufmerksamkeit")
        );
    }

    #[test]
    fn formatting_keeps_positional_and_escaped_braces() {
        assert_eq!(
            format("{{{} }} {1}", &[&"first", &"second"]),
            "{first } second"
        );
        assert_eq!(translate_plural("1 file", "{n} files", 4), "4 files");
    }

    #[test]
    fn plural_forms_follow_each_language() {
        let at = |lang: &str, ns: &[i64]| {
            ns.iter()
                .map(|&n| plural_index(lang, n))
                .collect::<Vec<_>>()
        };
        assert_eq!(at("de", &[0, 1, 2, 5]), [1, 0, 1, 1]);
        assert_eq!(at("fr", &[0, 1, 2]), [0, 0, 1]);
        assert_eq!(at("pt_BR", &[0, 1, 2]), [0, 0, 1]);
        assert_eq!(at("ja", &[0, 1, 7]), [0, 0, 0]);
        assert_eq!(at("pl", &[1, 2, 5, 12, 22, 25]), [0, 1, 2, 2, 1, 2]);
        assert_eq!(at("ru", &[1, 2, 5, 11, 21, 22, 111]), [0, 1, 2, 2, 0, 1, 2]);
        assert_eq!(at("cs", &[1, 3, 5]), [0, 1, 2]);
        assert_eq!(at("uk", &[1, 2, 5, 11, 21, 22, 111]), [0, 1, 2, 2, 0, 1, 2]);
        assert_eq!(at("sv", &[0, 1, 2, 5]), [1, 0, 1, 1]);
    }

    #[test]
    fn an_empty_text_stays_empty_in_every_language() {
        // the advanced settings without a hint or a unit once showed the catalog's header there
        for language in AVAILABLE_LANGUAGES {
            assert_eq!(translate_into(language, ""), "", "{language}");
            assert_ne!(translate_into(language, "Accounts"), "", "{language}");
        }
        assert_eq!(translate_into("de", "Accounts"), "Konten");
    }

    #[test]
    fn english_first_beats_a_later_translation() {
        assert_eq!(language_from_values(["en_US:de"]), "en");
        assert_eq!(language_from_values(["C"]), "en");
        assert_eq!(language_from_values(["de_AT.UTF-8"]), "de");
    }

    #[test]
    fn windows_names_for_languages_are_understood() {
        let of = |names: &[&str]| {
            language_from_windows(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(of(&["de-CH"]), "de");
        assert_eq!(of(&["pt-BR", "en-US"]), "pt_BR");
        assert_eq!(of(&["zh-Hans-CN"]), "zh_CN");
        assert_eq!(of(&["zh-CN"]), "zh_CN");
        assert_eq!(of(&["zh-Hant-TW", "ja-JP"]), "ja", "that isn't the same");
        assert_eq!(of(&["en-GB", "de-DE"]), "en");
        assert_eq!(of(&["rm-CH", "it-CH"]), "it", "the next one that's there");
        assert_eq!(of(&[]), "en");
    }

    #[cfg(windows)]
    #[test]
    fn windows_says_its_languages() {
        let all = windows_languages();
        assert!(!all.is_empty() && all.iter().all(|l| l.is_ascii() && !l.contains('\0')));
    }

    #[test]
    fn a_message_given_as_an_expression_is_what_comes_back() {
        // tr!(expression) once returned a fixed sentence whatever it was given
        let label = "Some label from a table";
        assert_eq!(crate::tr!(label), "Some label from a table");
        let words: &&str = &"Another one";
        assert_eq!(crate::tr!(*words), "Another one");
        assert_eq!(crate::tr!(String::from("Built text")), "Built text");
        assert_eq!(crate::tr!(if label.is_empty() { "a" } else { "b" }), "b");
    }
}
