//! What DriveDeck and DriveDeck Photos share: the app's folders and the OneDrive client's config
//! (`core`), Microsoft Graph (`graph`), Nextcloud (`nextcloud`) and the translations with `tr!` (`i18n`). Nothing here knows
//! about either app's windows.

pub mod cloud;
pub mod core;
pub mod graph;
pub mod i18n;
pub mod live;
pub mod nextcloud;
pub mod package;
pub mod rules;
pub mod shared;
pub mod signin;
pub mod tailnet;
pub mod trust;
