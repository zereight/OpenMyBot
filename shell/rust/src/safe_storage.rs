use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};

const TAG: &[u8] = b"v10";
const SALT: &[u8] = b"saltysalt";
const ROUNDS: u32 = 1003;
const IV: [u8; 16] = [b' '; 16];

pub fn decrypt(password: &[u8], stored: &[u8]) -> Result<String, &'static str> {
    let sealed = stored
        .strip_prefix(TAG)
        .ok_or("the store is not in the desktop app's format")?;
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password, SALT, ROUNDS, &mut key);
    let mut sealed = sealed.to_vec();
    let opened = cbc::Decryptor::<aes::Aes128>::new(&key.into(), &IV.into())
        .decrypt_padded_mut::<Pkcs7>(&mut sealed)
        .map_err(|_| "the store does not open with this computer's key")?;
    String::from_utf8(opened.to_vec()).map_err(|_| "the store does not hold text")
}

#[cfg(test)]
mod tests {
    use super::decrypt;

    const PASSWORD: &[u8] = include_bytes!("../tests/vectors/electron-43/password");
    const STORED: &[u8] = include_bytes!("../tests/vectors/electron-43/credentials.bin");
    const PLAIN: &str = include_str!("../tests/vectors/electron-43/plain.json");

    #[test]
    fn opens_what_electron_43_wrote() {
        assert_eq!(decrypt(PASSWORD, STORED).as_deref(), Ok(PLAIN));
    }

    #[test]
    fn says_why_a_store_does_not_open() {
        assert_eq!(
            decrypt(b"another key", STORED),
            Err("the store does not open with this computer's key")
        );
        assert_eq!(
            decrypt(PASSWORD, &STORED[3..]),
            Err("the store is not in the desktop app's format")
        );
        assert_eq!(
            decrypt(PASSWORD, &STORED[..STORED.len() - 1]),
            Err("the store does not open with this computer's key")
        );
        assert_eq!(
            decrypt(PASSWORD, b""),
            Err("the store is not in the desktop app's format")
        );
    }
}
