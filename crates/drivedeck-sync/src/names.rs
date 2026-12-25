//! All that's done with a name: comparing it as a drive does, and making another one out of it. Nothing else in this
//! program takes a name apart.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

/// What Linux takes, in bytes. (Nextcloud takes 250 letters, so what fits here fits there: a letter that needs only one
/// byte, and more than 250 of them, are the exception. See `marked`.)
const MOST: usize = 250;

/// What comes after the last dot is a kind of file only when it's as short as that.
const KIND: usize = 20;

/// "é" as one letter, as the server has it.
pub fn composed(name: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(name)
        .into_owned()
}

/// The same for all names that a drive takes for one and the same, if it ignores capital letters. Such drives go letter by
/// letter, and by capitals: "Σ" has two small letters, and both are the same for them. (But ı isn't I there, nor ſ S.)
pub fn fold(name: &str) -> String {
    let one = |c: char| {
        let mut up = c.to_uppercase();
        match (up.next(), up.next()) {
            (Some(u), None) if c.is_ascii() || !u.is_ascii() => u,
            _ => c,
        }
    };
    name.chars().map(one).collect()
}

/// "a.txt" -> "a" and ".txt". A folder, a hidden file, and a sentence with a dot in it have no kind.
fn parts(name: &[u8], dir: bool) -> (&[u8], &[u8]) {
    let dot = name.iter().rposition(|b| *b == b'.');
    let dot = dot.filter(|at| *at > 0 && !dir && name.len() - at <= KIND);
    name.split_at(dot.unwrap_or(name.len()))
}

/// The start of a name, never half a letter.
pub fn cut(name: &[u8], most: usize) -> &[u8] {
    if name.len() <= most {
        return name;
    }
    let mut at = most;
    while at > 0 && name[at] & 0xC0 == 0x80 {
        at -= 1;
    }
    &name[..at]
}

/// "a.txt" -> "a (2).txt", and still not too long.
pub fn marked(name: &OsStr, mark: &str, dir: bool) -> OsString {
    marked_within(name, mark, dir, MOST)
}

/// The same for a drive that takes less.
pub fn marked_within(name: &OsStr, mark: &str, dir: bool, most: usize) -> OsString {
    let (stem, kind) = parts(name.as_bytes(), dir);
    let room = most.saturating_sub(mark.len() + kind.len());
    OsString::from_vec([cut(stem, room), mark.as_bytes(), kind].concat())
}

/// The same for a name that's all letters.
pub fn marked_text(name: &str, mark: &str, dir: bool) -> String {
    let new = marked(name.as_ref(), mark, dir);
    new.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marked_name_keeps_its_kind_and_fits() {
        for (name, dir, want) in [
            ("a.txt", false, "a (2).txt"),
            ("a.txt", true, "a.txt (2)"),
            (".profile", false, ".profile (2)"),
            ("a", false, "a (2)"),
            ("a.tar.gz", false, "a.tar (2).gz"),
            (
                "1. a word or two and more",
                false,
                "1. a word or two and more (2)",
            ),
        ] {
            assert_eq!(marked_text(name, " (2)", dir), want);
        }
        for name in [
            format!("{}.txt", "あ".repeat(83)),
            "x".repeat(255),
            format!("1. {}", "word ".repeat(50)),
            format!("a.{}", "é".repeat(126)),
        ] {
            for mark in [" (2)", "-a computer with a long name-safeBackup-0001"] {
                for dir in [true, false] {
                    let new = marked_text(&name, mark, dir);
                    assert!(new.len() <= 255 && new.contains(mark), "{new}");
                    assert!(!new.contains('\u{fffd}'), "{new}");
                }
            }
        }
    }

    #[test]
    fn what_a_drive_takes_for_the_same() {
        let same = [("Docs", "dOCS"), ("ΦΟΡΟΣ", "φορος"), ("É", "é"), ("Я", "я")];
        same.iter().for_each(|(a, b)| assert_eq!(fold(a), fold(b)));
        let not = [("ß", "ss"), ("ı", "i"), ("ſ", "s"), ("a", "b")];
        not.iter().for_each(|(a, b)| assert_ne!(fold(a), fold(b)));
    }
}
