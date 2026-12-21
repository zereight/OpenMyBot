use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};

const TAG: &[u8] = b"v10";
const SALT: &[u8] = b"saltysalt";
const ROUNDS: u32 = 1003;
const IV: [u8; 16] = [b' '; 16];

fn key(password: &[u8]) -> [u8; 16] {
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password, SALT, ROUNDS, &mut key);
    key
}

pub fn encrypt(password: &[u8], text: &str) -> Vec<u8> {
    let mut sealed = text.as_bytes().to_vec();
    sealed.resize(text.len() + 16 - text.len() % 16, 0);
    cbc::Encryptor::<aes::Aes128>::new(&key(password).into(), &IV.into())
        .encrypt_padded_mut::<Pkcs7>(&mut sealed, text.len())
        .expect("the buffer holds the text and its padding");
    [TAG, &sealed].concat()
}

pub fn decrypt(password: &[u8], stored: &[u8]) -> Result<String, &'static str> {
    let sealed = stored
        .strip_prefix(TAG)
        .ok_or("the store is not in the desktop app's format")?;
    let key = key(password);
    let mut sealed = sealed.to_vec();
    let opened = cbc::Decryptor::<aes::Aes128>::new(&key.into(), &IV.into())
        .decrypt_padded_mut::<Pkcs7>(&mut sealed)
        .map_err(|_| "the store does not open with this computer's key")?;
    String::from_utf8(opened.to_vec()).map_err(|_| "the store does not hold text")
}

#[cfg(test)]
mod tests {
    use super::{decrypt, encrypt};

    const PASSWORD: &[u8] = include_bytes!("../tests/vectors/electron-43/password");
    const STORED: &[u8] = include_bytes!("../tests/vectors/electron-43/credentials.bin");
    const PLAIN: &str = include_str!("../tests/vectors/electron-43/plain.json");

    #[test]
    fn opens_what_electron_43_wrote() {
        assert_eq!(decrypt(PASSWORD, STORED).as_deref(), Ok(PLAIN));
    }

    #[test]
    fn writes_what_electron_43_wrote() {
        assert_eq!(encrypt(PASSWORD, PLAIN), STORED);
        assert_eq!(decrypt(PASSWORD, &encrypt(PASSWORD, "")).as_deref(), Ok(""));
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
