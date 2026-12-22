//! Translations: the lookup and tr! live in drivedeck-core (shared with DriveDeck Photos); the
//! window's own (Slint's bundled) translations are picked here.
pub use drivedeck_core::i18n::*;

pub fn select_bundled() {
    let language = language();
    if let Err(error) = slint::select_bundled_translation(language) {
        eprintln!("Couldn't select the {language} translation: {error}");
    }
}
