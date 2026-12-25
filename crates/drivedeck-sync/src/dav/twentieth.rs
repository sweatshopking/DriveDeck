//! What the twentieth round of reading tried.
use super::*;

/// A server that isn't one: a list with a hundred thousand folders of tags in each other.
#[test]
#[ignore = "it ends the whole test program"]
fn a_list_as_deep_as_a_well() {
    let n = std::env::var("DD_DEEP").map_or(200_000, |n| n.parse().unwrap());
    let xml = format!(
        "<d:multistatus xmlns:d=\"DAV:\">{}{}</d:multistatus>",
        "<a>".repeat(n),
        "</a>".repeat(n)
    );
    // (as a transfer's thread has it)
    let r = std::thread::spawn(move || parse(&xml).is_some()).join();
    println!("{r:?}");
}
