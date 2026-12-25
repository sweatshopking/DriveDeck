//! What the nineteenth round of reading tried.
use super::*;

/// "Log-in credentials, save in session" is one of the ways to connect a storage to a Nextcloud. Then the server calls it
/// "external-session" (`ExternalMountPoint::getMountType`). DriveDeck shows it unticked, as any other storage (`kind_of` in
/// drivedeck-core), and so nothing of it may come here.
#[test]
fn a_storage_opened_with_the_sign_in_is_a_storage_too() {
    let of = |kind: &str| {
        let xml = format!(
            r#"<d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns"><d:response>
            <d:href>/remote.php/dav/files/anna/Big/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype>
            <d:getetag>"1"</d:getetag><oc:fileid>7</oc:fileid><nc:mount-type>{kind}</nc:mount-type></d:prop>
            <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
        );
        parse(&xml).unwrap().remove(0).item.mount
    };
    assert_eq!(of("external"), "external");
    // (all that the engine asks is whether it's just that)
    assert_eq!(of("external-session"), "external");
}
