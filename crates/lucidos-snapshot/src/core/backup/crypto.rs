use std::fmt;
use std::io::{Read, Write};
use std::str::FromStr;

use aes_gcm::aead::generic_array::typenum::U12;
use aes_gcm::aead::{Aead, OsRng};
use aes_gcm::{AeadCore, Aes256Gcm, Key, KeyInit};
use age::secrecy::{ExposeSecret, SecretString};
use lucidos_gateway_constants::backup_archive::{AGE_SUFFIX, LEGACY_SUFFIX};

use lucidos_store::core::secret_store::SecretKey;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const MAGIC: &[u8; 8] = b"LUCIDOS1";

/// INVARIANT: Pre-rebrand magic. Still recognized on read so backups produced before
/// the cognos→lucidos rename remain decryptable.
const LEGACY_MAGIC: &[u8; 8] = b"COGNOS01";

const AGE_MAGIC: &[u8; 8] = b"age-encr";

const CHUNK_SIZE: usize = 1_048_576;

const AGE_KEY_PREFIX: &str = "AGE-SECRET-KEY-";

pub enum BackupRecipient {
    Pq(age::pq::Recipient),
    #[allow(deprecated)]
    X25519(age::x25519::Recipient),
}

impl BackupRecipient {
    fn as_recipient(&self) -> &dyn age::Recipient {
        match self {
            Self::Pq(recipient) => recipient,
            Self::X25519(recipient) => recipient,
        }
    }
}

impl FromStr for BackupRecipient {
    type Err = BoxError;

    fn from_str(text: &str) -> Result<Self, BoxError> {
        parse_pasted_recipient(text)
    }
}

impl fmt::Display for BackupRecipient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pq(recipient) => write!(f, "{recipient}"),
            Self::X25519(recipient) => write!(f, "{recipient}"),
        }
    }
}

pub enum BackupIdentity {
    Pq(age::pq::Identity),
    X25519(age::x25519::Identity),
}

impl BackupIdentity {
    pub fn to_public(&self) -> BackupRecipient {
        match self {
            Self::Pq(identity) => BackupRecipient::Pq(identity.to_public()),
            #[allow(deprecated)]
            Self::X25519(identity) => BackupRecipient::X25519(identity.to_public()),
        }
    }

    fn as_identity(&self) -> &dyn age::Identity {
        match self {
            Self::Pq(identity) => identity,
            Self::X25519(identity) => identity,
        }
    }
}

pub enum SealingKey {
    Recipient(BackupRecipient),
    Legacy(SecretKey),
}

impl SealingKey {
    pub fn archive_suffix(&self) -> &'static str {
        match self {
            Self::Recipient(_) => AGE_SUFFIX,
            Self::Legacy(_) => LEGACY_SUFFIX,
        }
    }
}

pub enum OpeningKey {
    Age(BackupIdentity),
    Legacy(SecretKey),
}

impl FromStr for OpeningKey {
    type Err = BoxError;

    fn from_str(text: &str) -> Result<Self, BoxError> {
        let text = text.trim();
        if text.to_ascii_uppercase().starts_with(AGE_KEY_PREFIX) {
            return Ok(Self::Age(parse_backup_key(text)?));
        }
        SecretKey::from_base64(text).map(Self::Legacy).map_err(|_| {
            "not a backup key: paste the key that starts with AGE-SECRET-KEY-, \
             or the base64 key of an older .enc backup"
                .into()
        })
    }
}

/// Bech32 ignores case, but age's parsers take only its canonical case: uppercase for a
/// backup key, lowercase for a recipient. A key pasted in the other case still parses.
pub fn parse_backup_key(text: &str) -> Result<BackupIdentity, BoxError> {
    let text = SecretString::from(text.trim().to_ascii_uppercase());
    let text = text.expose_secret();
    if let Ok(identity) = age::pq::Identity::from_str(text) {
        return Ok(BackupIdentity::Pq(identity));
    }
    if let Ok(identity) = age::x25519::Identity::from_str(text) {
        return Ok(BackupIdentity::X25519(identity));
    }
    Err("not a valid backup key: it should start with AGE-SECRET-KEY-".into())
}

pub fn parse_pasted_recipient(text: &str) -> Result<BackupRecipient, BoxError> {
    let text = text.trim().to_ascii_lowercase();
    if let Ok(recipient) = age::pq::Recipient::from_str(&text) {
        return Ok(BackupRecipient::Pq(recipient));
    }
    #[allow(deprecated)]
    if let Ok(recipient) = age::x25519::Recipient::from_str(&text) {
        return Ok(BackupRecipient::X25519(recipient));
    }
    if text.to_ascii_uppercase().contains(AGE_KEY_PREFIX) {
        Err("that is a secret backup key: paste its public key, which starts with age1".into())
    } else {
        Err("not a valid age public key: paste the whole key that starts with age1".into())
    }
}

pub fn generate_key_pair() -> (BackupIdentity, BackupRecipient) {
    let identity = age::pq::Identity::generate();
    let recipient = identity.to_public();
    (BackupIdentity::Pq(identity), BackupRecipient::Pq(recipient))
}

pub fn backup_key_text(identity: &BackupIdentity) -> String {
    match identity {
        BackupIdentity::Pq(identity) => identity.to_string().expose_secret().to_string(),
        BackupIdentity::X25519(identity) => identity.to_string().expose_secret().to_string(),
    }
}

pub fn seal(key: &SealingKey, input: impl Read, output: &mut impl Write) -> Result<(), BoxError> {
    match key {
        SealingKey::Recipient(recipient) => seal_to_recipient(recipient, input, output),
        SealingKey::Legacy(key) => encrypt_legacy(key.as_bytes(), input, output),
    }
}

pub fn open(
    key: &OpeningKey,
    mut input: impl Read,
    output: &mut impl Write,
) -> Result<(), BoxError> {
    let mut header = [0u8; 8];
    input
        .read_exact(&mut header)
        .map_err(|e| format!("not a backup archive: {e}"))?;
    match (&header, key) {
        (AGE_MAGIC, OpeningKey::Age(identity)) => {
            let rejoined = std::io::Cursor::new(header).chain(input);
            open_age(identity, rejoined, output)
        }
        (AGE_MAGIC, OpeningKey::Legacy(_)) => Err(
            "this is an age backup: open it with the backup key that starts with AGE-SECRET-KEY-"
                .into(),
        ),
        (MAGIC | LEGACY_MAGIC, OpeningKey::Legacy(key)) => {
            decrypt_legacy_body(key.as_bytes(), &mut input, output)
        }
        (MAGIC | LEGACY_MAGIC, OpeningKey::Age(_)) => Err(
            "this is an older .enc backup: open it with the base64 backup key it was made with"
                .into(),
        ),
        _ => Err(
            "not a backup archive: the file starts with neither an age nor a LUCIDOS1 header"
                .into(),
        ),
    }
}

fn seal_to_recipient(
    recipient: &BackupRecipient,
    mut input: impl Read,
    output: &mut impl Write,
) -> Result<(), BoxError> {
    let encryptor = age::Encryptor::with_recipients(std::iter::once(recipient.as_recipient()))?;
    let mut writer = encryptor.wrap_output(output)?;
    std::io::copy(&mut input, &mut writer)?;
    writer.finish()?;
    Ok(())
}

fn open_age(
    identity: &BackupIdentity,
    input: impl Read,
    output: &mut impl Write,
) -> Result<(), BoxError> {
    let decryptor =
        age::Decryptor::new(input).map_err(|e| format!("not a valid age backup: {e}"))?;
    let mut reader = decryptor
        .decrypt(std::iter::once(identity.as_identity()))
        .map_err(|e| match e {
            age::DecryptError::NoMatchingKeys => {
                "this backup key does not open this archive".to_string()
            }
            other => format!("cannot open the archive: {other}"),
        })?;
    std::io::copy(&mut reader, output)
        .map_err(|e| format!("the archive is damaged or incomplete: {e}"))?;
    Ok(())
}

/// INVARIANT: The legacy format.
///
/// Layout: MAGIC(8) || nonce_prefix(8) || [chunk_len(4 LE) || ciphertext+tag]* || end_marker(4 zero bytes).
/// Each chunk uses the nonce nonce_prefix(8) || chunk_index(4 LE).
fn encrypt_legacy(
    key: &[u8],
    mut input: impl Read,
    output: &mut impl Write,
) -> Result<(), BoxError> {
    let key = Key::<Aes256Gcm>::from_slice(key);
    let cipher = Aes256Gcm::new(key);

    let full_nonce = Aes256Gcm::generate_nonce(OsRng);
    let nonce_prefix: [u8; 8] = full_nonce[..8].try_into().unwrap();

    output.write_all(MAGIC)?;
    output.write_all(&nonce_prefix)?;

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut chunk_index: u32 = 0;

    loop {
        let bytes_read = read_full(&mut input, &mut buf)?;
        if bytes_read == 0 {
            output.write_all(&0u32.to_le_bytes())?;
            break;
        }

        let nonce = make_nonce(&nonce_prefix, chunk_index);
        let ciphertext = cipher
            .encrypt(&nonce, &buf[..bytes_read])
            .map_err(|e| format!("encryption failed at chunk {chunk_index}: {e}"))?;

        output.write_all(&(bytes_read as u32).to_le_bytes())?;
        output.write_all(&ciphertext)?;

        chunk_index = chunk_index
            .checked_add(1)
            .ok_or("too many chunks: nonce counter overflow")?;
    }

    Ok(())
}

fn decrypt_legacy_body(
    key: &[u8],
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<(), BoxError> {
    let key = Key::<Aes256Gcm>::from_slice(key);
    let cipher = Aes256Gcm::new(key);

    let mut nonce_prefix = [0u8; 8];
    input.read_exact(&mut nonce_prefix)?;

    let mut chunk_index: u32 = 0;

    loop {
        let mut len_bytes = [0u8; 4];
        input.read_exact(&mut len_bytes)?;
        let chunk_len = u32::from_le_bytes(len_bytes) as usize;

        if chunk_len == 0 {
            break;
        }

        // INVARIANT: `encrypt_legacy` never writes a chunk larger than CHUNK_SIZE, so a
        // bigger length means a corrupt or hostile archive. The length is four
        // bytes read straight out of a downloaded file. Unchecked, the
        // allocation below zeroes up to 4 GiB before the short read can fail,
        // which OOM-kills the engine instead of failing the restore.
        if chunk_len > CHUNK_SIZE {
            return Err(format!(
                "corrupt archive: chunk {chunk_index} declares {chunk_len} bytes, \
                 above the {CHUNK_SIZE}-byte maximum"
            )
            .into());
        }

        let ct_len = chunk_len + 16;
        let mut ciphertext = vec![0u8; ct_len];
        input.read_exact(&mut ciphertext)?;

        let nonce = make_nonce(&nonce_prefix, chunk_index);
        let plaintext = cipher
            .decrypt(&nonce, ciphertext.as_ref())
            .map_err(|e| format!("decryption failed at chunk {chunk_index}: {e}"))?;

        output.write_all(&plaintext)?;

        chunk_index = chunk_index.checked_add(1).ok_or("too many chunks")?;
    }

    Ok(())
}

fn make_nonce(prefix: &[u8; 8], index: u32) -> aes_gcm::Nonce<U12> {
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes[..8].copy_from_slice(prefix);
    nonce_bytes[8..].copy_from_slice(&index.to_le_bytes());
    nonce_bytes.into()
}

fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> Result<usize, std::io::Error> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..])? {
            0 => break,
            n => total += n,
        }
    }
    Ok(total)
}

#[cfg(test)]
#[path = "crypto_tests.rs"]
mod tests;
