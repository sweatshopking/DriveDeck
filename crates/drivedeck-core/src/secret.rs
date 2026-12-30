// SPDX-FileCopyrightText: © 2026 sweatshopking
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeps a password on Windows so that only this person can read it, and only on this PC: Windows does
//! it, with a key of its own for each of its users. (On Linux it's in a file only its owner can read.)

use std::io;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

pub fn seal(plain: &[u8]) -> io::Result<Vec<u8>> {
    through(plain, |i, o| unsafe {
        let (none, no) = (std::ptr::null(), std::ptr::null());
        CryptProtectData(
            i,
            none,
            no,
            no.cast(),
            no.cast(),
            CRYPTPROTECT_UI_FORBIDDEN,
            o,
        )
    })
}

/// An error for what another person or another PC sealed.
pub fn open(sealed: &[u8]) -> io::Result<Vec<u8>> {
    through(sealed, |i, o| unsafe {
        let no = std::ptr::null();
        CryptUnprotectData(
            i,
            std::ptr::null_mut(),
            no,
            no.cast(),
            no.cast(),
            CRYPTPROTECT_UI_FORBIDDEN,
            o,
        )
    })
}

fn through(
    what: &[u8],
    how: impl FnOnce(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> i32,
) -> io::Result<Vec<u8>> {
    let given = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(what.len()).map_err(io::Error::other)?,
        pbData: what.as_ptr().cast_mut(),
    };
    let mut got = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    if how(&given, &mut got) == 0 {
        return Err(io::Error::last_os_error());
    }
    if got.pbData.is_null() {
        return Ok(Vec::new());
    }
    unsafe {
        let all = std::slice::from_raw_parts(got.pbData, got.cbData as usize).to_vec();
        LocalFree(got.pbData.cast());
        Ok(all)
    }
}

/// As text, for a file of settings.
pub fn seal_text(plain: &str) -> io::Result<String> {
    let sealed = seal(plain.as_bytes())?;
    Ok(sealed.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn open_text(sealed: &str) -> io::Result<String> {
    let bytes = sealed.as_bytes().chunks(2).map(|two| {
        let two = std::str::from_utf8(two).map_err(io::Error::other)?;
        u8::from_str_radix(two, 16).map_err(io::Error::other)
    });
    String::from_utf8(open(&bytes.collect::<io::Result<Vec<u8>>>()?)?).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_sealed_opens_again() {
        for s in ["", "made-up", "Zoë 日本", &"long ".repeat(2000)] {
            let sealed = seal_text(s).unwrap();
            assert_eq!(open_text(&sealed).unwrap(), s);
            assert!(s.is_empty() || !sealed.contains(s));
        }
        // damaged, or not from here
        let mut other = seal(b"made-up").unwrap();
        *other.last_mut().unwrap() ^= 1;
        assert!(open(&other).is_err() && open(b"").is_err());
        assert!(open_text("no").is_err() && open_text("é").is_err());
    }
}
