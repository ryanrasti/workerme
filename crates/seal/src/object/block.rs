//! One block: its bytes, keys, nonces, and what its tag authenticates.
//!
//! The promise: a block sealed at an [`Address`] only opens at that address. Which address belongs
//! where in an object is for the parent module, whose mistakes can't expose a key or repeat a
//! nonce, but can return the wrong plaintext.

use std::fmt;
use std::str::FromStr;

use chacha20poly1305::KeyInit;
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::Aead;
use chacha20poly1305::aead::Payload;
use hkdf::Hkdf;
use sha2::Sha256;
use zerocopy::FromBytes;
use zerocopy::Immutable;
use zerocopy::IntoBytes;
use zerocopy::KnownLayout;
use zerocopy::Unaligned;
use zerocopy::big_endian::U16;
use zerocopy::big_endian::U64;
use zeroize::Zeroizing;

/// Plaintext bytes in a full block.
pub const BLOCK: u64 = 65536;
const TAG: usize = 16;
/// Bytes a block adds to its plaintext.
pub const OVERHEAD: u64 = (size_of::<Header>() + TAG) as u64;

/// What a block starts with. The ciphertext and the tag follow.
#[repr(C)]
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
struct Header {
    /// The seal key's number, which also implies the format. Must stay first.
    key_id: u8,
    /// Random, and the same in all blocks of one upload, so versions of an object can't be mixed.
    upload: [u8; 16],
    /// The S3 part number, from 1. A PUT is part 1.
    part: U16,
    /// Plaintext bytes in this part. Gives the reader each block's expected position.
    part_size: U64,
    /// Random for every block.
    nonce: [u8; 24],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error(pub(super) &'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Error {}

/// Seal key number `id`. `init` derives it, as `seal` never holds the master secret.
#[allow(dead_code)] // Only tests use it so far.
pub fn derive_key(master: &[u8], id: u8) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(None, master)
        .expand(format!("seal/{id}").as_bytes(), key.as_mut_slice())
        .expect("32 bytes is a valid HKDF-SHA256 length");
    key
}

/// The seal keys, numbered from 0. Writes use the last.
pub struct Keys(Vec<XChaCha20Poly1305>);

impl Keys {
    /// `keys[i]` must be key number `i`: a missing or misplaced one shifts the others' numbers.
    pub fn new(keys: &[Zeroizing<[u8; 32]>]) -> Result<Self, Error> {
        if keys.is_empty() || keys.len() > 256 {
            return Err(Error("need 1 to 256 seal keys"));
        }
        Ok(Self(keys.iter().map(|k| XChaCha20Poly1305::new((&**k).into())).collect()))
    }

    fn last_id(&self) -> u8 {
        (self.0.len() - 1) as u8
    }

    fn get(&self, id: u8) -> Result<&XChaCha20Poly1305, Error> {
        self.0.get(id as usize).ok_or(Error("unknown seal key"))
    }
}

/// See [`Header::upload`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upload([u8; 16]);

impl Upload {
    pub fn random() -> Self {
        Self(random())
    }
}

/// As 32 hex digits.
impl fmt::Display for Upload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl FromStr for Upload {
    type Err = Error;

    fn from_str(hex: &str) -> Result<Self, Error> {
        let mut upload = [0; 16];
        hex::decode_to_slice(hex, &mut upload).map_err(|_| Error("not 32 hex digits"))?;
        Ok(Self(upload))
    }
}

/// Where a block belongs.
pub struct Address<'a> {
    /// Percent-decoded, and without the bucket's name. S3 calls it the object's key.
    pub object_name: &'a str,
    pub upload: Upload,
    pub part: u16,
    /// Plaintext bytes in the part.
    pub part_size: u64,
    /// The block's index in the part.
    pub index: u32,
}

impl Address<'_> {
    fn header(&self, key_id: u8, nonce: [u8; 24]) -> Header {
        Header {
            key_id,
            upload: self.upload.0,
            part: self.part.into(),
            part_size: self.part_size.into(),
            nonce,
        }
    }

    /// What the block's tag authenticates besides its ciphertext.
    fn aad(&self, header: &Header) -> Vec<u8> {
        [
            // Every field, so that none can be changed.
            header.as_bytes(),
            // So that blocks can't be reordered in their part. Not stored, as the reader knows it
            // from the block's position.
            &self.index.to_be_bytes(),
            // So that blocks can't be moved to another object. Not stored, as the reader asked for
            // it. Without the bucket's name, so that a bucket can be copied elsewhere. Last, as
            // only its length varies.
            self.object_name.as_bytes(),
        ]
        .concat()
    }

    /// Plaintext bytes in the block.
    fn plain_len(&self) -> Result<u64, Error> {
        let index = u64::from(self.index);
        if index >= block_count(self.part_size) {
            return Err(Error("block past the end of the part"));
        }
        let left = self.part_size - index * BLOCK;
        Ok(left.min(BLOCK))
    }
}

/// Blocks in an object, or in one part, of `plain` bytes.
pub fn block_count(plain: u64) -> u64 {
    if plain == 0 {
        return 1; // An empty object is one empty block.
    }
    plain.div_ceil(BLOCK)
}

/// Seals `plain`, which must be all of the block's plaintext.
pub fn seal(keys: &Keys, at: &Address, plain: &[u8]) -> Result<Vec<u8>, Error> {
    seal_with(random(), keys, at, plain)
}

/// Using a nonce twice with one key exposes both plaintexts. Only tests choose one.
fn seal_with(nonce: [u8; 24], keys: &Keys, at: &Address, plain: &[u8]) -> Result<Vec<u8>, Error> {
    if plain.len() as u64 != at.plain_len()? {
        return Err(Error("wrong plaintext length for this block"));
    }
    let header = at.header(keys.last_id(), nonce);
    let payload = Payload { msg: plain, aad: &at.aad(&header) };
    let sealed = keys
        .get(header.key_id)?
        .encrypt((&header.nonce).into(), payload)
        .map_err(|_| Error("encryption failed"))?;
    Ok([header.as_bytes(), &sealed].concat())
}

/// Opens a block that must have been sealed at `at`.
pub fn open(keys: &Keys, at: &Address, block: &[u8]) -> Result<Vec<u8>, Error> {
    if block.len() as u64 != at.plain_len()? + OVERHEAD {
        return Err(Error("wrong block length"));
    }
    let (stored, sealed) = Header::ref_from_prefix(block).map_err(|_| Error("short block"))?;
    let expected = at.header(stored.key_id, stored.nonce);
    if stored.as_bytes() != expected.as_bytes() {
        return Err(Error("block out of place"));
    }
    let payload = Payload { msg: sealed, aad: &at.aad(&expected) };
    keys.get(expected.key_id)?
        .decrypt((&expected.nonce).into(), payload)
        .map_err(|_| Error("block failed authentication"))
}

/// The start of an object, from [`open_first`].
pub struct First {
    pub upload: Upload,
    /// Plaintext bytes in part 1.
    pub part_size: u64,
    pub plain: Vec<u8>,
}

/// Opens an object's first block: the one whose address can be checked without knowing the size of
/// the object's parts, as it's always the first of part 1.
pub fn open_first(keys: &Keys, object_name: &str, block: &[u8]) -> Result<First, Error> {
    let (unverified, _) = Header::ref_from_prefix(block).map_err(|_| Error("short block"))?;
    let upload = Upload(unverified.upload);
    let part_size = unverified.part_size.get();
    // Opening the block verifies both.
    let plain = open(keys, &Address { object_name, upload, part: 1, part_size, index: 0 }, block)?;
    Ok(First { upload, part_size, plain })
}

/// From the operating system.
fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the operating system has randomness");
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPLOAD: Upload = Upload([7; 16]);

    fn keys(n: u8) -> Keys {
        let keys: Vec<_> = (0..n).map(|id| derive_key(b"master secret", id)).collect();
        Keys::new(&keys).unwrap()
    }

    /// The last block of a part, which holds 5 bytes.
    fn address() -> Address<'static> {
        Address {
            object_name: "a/b.txt",
            upload: UPLOAD,
            part: 3,
            part_size: 2 * BLOCK + 5,
            index: 2,
        }
    }

    /// Computed by an independent implementation. If this changes, stored objects are unreadable.
    #[test]
    fn known_block() {
        let expected = "007b65e9e2871efce595a1729a9bcd4b9f00030000000000000005000102030405060708090a0b0c0d0e0f10111213141516173f8fa72012ac254307818447fd9ccb1df9c21113c0";
        let upload = "7b65e9e2871efce595a1729a9bcd4b9f".parse().unwrap();
        let at = Address { upload, part_size: 5, index: 0, ..address() };
        let nonce = std::array::from_fn(|i| i as u8);
        let block = seal_with(nonce, &keys(1), &at, b"hello").unwrap();
        let hex: String = block.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, expected);
    }

    #[test]
    fn opens_only_at_its_address() {
        let keys = keys(1);
        let block = seal(&keys, &address(), b"hello").unwrap();
        assert_eq!(open(&keys, &address(), &block).unwrap(), b"hello");
        let others = [
            Address { object_name: "a/b.tx", ..address() },
            Address { upload: Upload([8; 16]), ..address() },
            Address { part: 4, ..address() },
            Address { part_size: 3 * BLOCK + 5, index: 3, ..address() },
            Address { part_size: BLOCK + 5, index: 1, ..address() },
        ];
        for (i, other) in others.iter().enumerate() {
            assert!(open(&keys, other, &block).is_err(), "other {i}");
        }
    }

    #[test]
    fn the_index_is_authenticated() {
        // Full blocks of one part have the same header but for the nonce.
        let keys = keys(1);
        let at = |index| Address { index, ..address() };
        let block = seal(&keys, &at(0), &[1; BLOCK as usize]).unwrap();
        assert_eq!(open(&keys, &at(1), &block), Err(Error("block failed authentication")));
    }

    #[test]
    fn every_byte_is_authenticated() {
        let keys = keys(2);
        let block = seal(&keys, &address(), b"hello").unwrap();
        for i in 0..block.len() {
            let mut bad = block.clone();
            bad[i] ^= 1;
            assert!(open(&keys, &address(), &bad).is_err(), "byte {i}");
        }
        for len in 0..block.len() {
            assert!(open(&keys, &address(), &block[..len]).is_err(), "{len} bytes");
        }
        assert!(open(&keys, &address(), &[&block[..], &[0]].concat()).is_err());
    }

    #[test]
    fn first_block() {
        let keys = keys(2);
        let first = Address { part: 1, part_size: 5, index: 0, ..address() };
        let block = seal(&keys, &first, b"hello").unwrap();
        let opened = open_first(&keys, first.object_name, &block).unwrap();
        assert_eq!((opened.upload, opened.part_size), (UPLOAD, 5));
        assert_eq!(opened.plain, b"hello");
        for i in 0..block.len() {
            let mut bad = block.clone();
            bad[i] ^= 1;
            assert!(open_first(&keys, first.object_name, &bad).is_err(), "byte {i}");
        }
        for at in [Address { part: 2, ..first }, address()] {
            let block = seal(&keys, &at, b"hello").unwrap();
            assert!(open_first(&keys, at.object_name, &block).is_err());
        }
    }

    #[test]
    fn nonces_are_fresh() {
        let keys = keys(1);
        let nonce = |_| seal(&keys, &address(), b"hello").unwrap()[27..51].to_vec();
        let nonces: std::collections::HashSet<_> = (0..100).map(nonce).collect();
        assert_eq!(nonces.len(), 100);
    }

    #[test]
    fn uploads() {
        assert_ne!(Upload::random(), Upload::random());
        let upload = Upload(std::array::from_fn(|i| i as u8));
        assert_eq!(upload.to_string(), "000102030405060708090a0b0c0d0e0f");
        assert_eq!(upload.to_string().parse(), Ok(upload));
        for bad in ["", "00", "+00102030405060708090a0b0c0d0e0f"] {
            assert!(bad.parse::<Upload>().is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_have_limits() {
        assert!(Keys::new(&[]).is_err());
        let many = vec![derive_key(b"master secret", 0); 257];
        assert!(Keys::new(&many[..256]).is_ok());
        assert!(Keys::new(&many).is_err());
    }

    #[test]
    fn wrong_lengths_are_refused() {
        let keys = keys(1);
        let at = |index| Address { index, ..address() };
        assert!(seal(&keys, &at(0), b"hello").is_err());
        assert!(seal(&keys, &at(2), b"hello!").is_err());
        assert!(seal(&keys, &at(3), b"").is_err());
    }
}
