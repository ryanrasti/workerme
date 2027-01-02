//! An object's contents, as stored in the bucket.
//!
//! An object is a sequence of blocks: a header, the ciphertext, and a tag, as `block` specifies.
//! Each block holds 64 KiB of plaintext; only the object's last may hold less. An empty object is one
//! empty block. So a stored size gives the plaintext size, and an offset gives the block that holds
//! it, whether the object came from one PUT or a multipart upload.
//!
//! A multipart upload's parts must be numbered from 1 without gaps, and be equal multiples of
//! 64 KiB, except a last one that may be smaller, but not empty unless it's the only one. A PUT is
//! part 1, of any size.

mod block;

use std::fmt;
use std::str::FromStr;

use block::Address;
pub use block::BLOCK;
pub use block::Error;
pub use block::Keys;
use block::OVERHEAD;
use block::Upload;
use block::block_count;

/// Stored bytes of a full block.
pub const STORED_BLOCK: u64 = BLOCK + OVERHEAD;
/// S3's limit on part numbers.
pub const MAX_PART: u16 = 10_000;
/// S3's limit on the stored size of a part, or of a PUT.
pub const MAX_STORED_PART: u64 = 5 << 30;

/// The stored size of an object, or of one part, of `plain` bytes.
pub fn stored_size(plain: u64) -> Result<u64, Error> {
    let overhead = block_count(plain) * OVERHEAD;
    plain.checked_add(overhead).ok_or(Error("object too large"))
}

/// The plaintext size of an object, or of one part, of `stored` bytes. Only as true as `stored`.
pub fn plain_size(stored: u64) -> Result<u64, Error> {
    if stored == OVERHEAD {
        return Ok(0);
    }
    let full_blocks = stored / STORED_BLOCK;
    let last_block = stored % STORED_BLOCK;
    if full_blocks > 0 && last_block == 0 {
        return Ok(full_blocks * BLOCK);
    }
    if last_block > OVERHEAD {
        return Ok(full_blocks * BLOCK + last_block - OVERHEAD);
    }
    Err(Error("not the size of a sealed object"))
}

/// Checks the plaintext sizes of the parts that make up an object, in order, against the rules above:
/// `Opener` couldn't read an object that broke them.
pub fn check_parts(sizes: &[u64]) -> Result<(), Error> {
    let [others @ .., last] = sizes else { return Err(Error("no parts")) };
    let Some(first) = others.first() else { return Ok(()) };
    if *first == 0 || !first.is_multiple_of(BLOCK) {
        return Err(Error("parts but the last must be multiples of 64 KiB"));
    }
    if others.iter().any(|size| size != first) {
        return Err(Error("parts but the last must be of equal size"));
    }
    if *last == 0 || last > first {
        return Err(Error(
            "the last part must be smaller than the others, or equal, and not empty",
        ));
    }
    Ok(())
}

/// A multipart upload's ID, as the client sees it: `<store ID>.<upload in hex>`. The client sends it
/// back with each part, so nodes agree on `upload` without sharing state. `upload` can't come from
/// the store's ID alone, which the bucket could use twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadId {
    store_id: String,
    upload: Upload,
}

impl UploadId {
    /// For an upload the store just created.
    pub fn new(store_id: &str) -> Self {
        Self { store_id: store_id.to_owned(), upload: Upload::random() }
    }

    /// The ID to use in requests to the store.
    pub fn store_id(&self) -> &str {
        &self.store_id
    }
}

impl fmt::Display for UploadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.store_id, self.upload)
    }
}

impl FromStr for UploadId {
    type Err = Error;

    fn from_str(id: &str) -> Result<Self, Error> {
        let (store_id, upload) = id.rsplit_once('.').ok_or(Error("not an upload ID of ours"))?;
        if store_id.is_empty() {
            // To the store, the request could be about the object itself.
            return Err(Error("no store's upload ID"));
        }
        Ok(Self { store_id: store_id.to_owned(), upload: upload.parse()? })
    }
}

/// Seals the body of one PUT or UploadPart, block by block.
pub struct Sealer<'a> {
    keys: &'a Keys,
    /// The next block's address.
    next: Address<'a>,
}

impl<'a> Sealer<'a> {
    pub fn for_put(keys: &'a Keys, object_name: &'a str, size: u64) -> Result<Self, Error> {
        Self::new(keys, object_name, Upload::random(), 1, size)
    }

    pub fn for_part(
        keys: &'a Keys,
        object_name: &'a str,
        upload_id: &UploadId,
        part: u16,
        size: u64,
    ) -> Result<Self, Error> {
        Self::new(keys, object_name, upload_id.upload, part, size)
    }

    fn new(
        keys: &'a Keys,
        object_name: &'a str,
        upload: Upload,
        part: u16,
        part_size: u64,
    ) -> Result<Self, Error> {
        if part == 0 || part > MAX_PART {
            return Err(Error("part number out of range"));
        }
        if stored_size(part_size)? > MAX_STORED_PART {
            return Err(Error("part too large"));
        }
        if part_size == 0 && part > 1 {
            return Err(Error("empty part"));
        }
        Ok(Self { keys, next: Address { object_name, upload, part, part_size, index: 0 } })
    }

    /// Seals the body's next block. All but the last must be full.
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, Error> {
        let block = block::seal(self.keys, &self.next, plain)?;
        self.next.index += 1;
        Ok(block)
    }
}

/// Opens the blocks of one version of an object.
#[derive(Clone, Debug)]
pub struct Opener {
    object_name: String,
    /// The object's plaintext size.
    size: u64,
    upload: Upload,
    /// The first part's plaintext size, which every part but the last shares.
    part_size: u64,
}

impl Opener {
    /// Starts reading an object, from its first block. That block gives the part size and `upload`,
    /// which are needed to check where every other block belongs. It must be whole, as nothing in it
    /// can be trusted until its tag is checked. `stored` is the object's stored size.
    pub fn first(
        keys: &Keys,
        object_name: &str,
        stored: u64,
        block: &[u8],
    ) -> Result<(Self, Vec<u8>), Error> {
        let size = plain_size(stored)?;
        let block::First { upload, part_size, plain } =
            block::open_first(keys, object_name, block)?;
        if part_size > size {
            return Err(Error("truncated object"));
        }
        let has_more_parts = part_size < size;
        let is_aligned = part_size > 0 && part_size.is_multiple_of(BLOCK);
        if has_more_parts && !is_aligned {
            return Err(Error("unaligned part"));
        }
        Ok((Self { object_name: object_name.to_owned(), size, upload, part_size }, plain))
    }

    /// The object's plaintext size, from the stored size the bucket gave. Only opening the last
    /// block verifies it, and even that can't tell if whole trailing parts are missing.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Where block `i` of the object belongs. Security depends on this: a block opens wherever this
    /// says it was sealed.
    fn address(&self, i: u64) -> Result<Address<'_>, Error> {
        if i >= block_count(self.size) {
            return Err(Error("block past the end of the object"));
        }
        let blocks_per_part = block_count(self.part_size);
        let parts_before = i / blocks_per_part;
        let index = i % blocks_per_part;

        let left = self.size - parts_before * self.part_size;
        Ok(Address {
            object_name: &self.object_name,
            upload: self.upload,
            part: u16::try_from(parts_before + 1).map_err(|_| Error("too many parts"))?,
            part_size: left.min(self.part_size),
            index: u32::try_from(index).map_err(|_| Error("part too large"))?,
        })
    }

    /// Opens block `i` of the object, counted from 0, which holds the plaintext from `i * BLOCK`.
    pub fn open(&self, keys: &Keys, i: u64, block: &[u8]) -> Result<Vec<u8>, Error> {
        block::open(keys, &self.address(i)?, block)
    }
}

#[cfg(test)]
mod tests {
    use super::block::derive_key;
    use super::*;

    const NAME: &str = "a/b.txt";
    const B: usize = BLOCK as usize;

    /// The first `n` keys.
    fn keys(n: u8) -> Keys {
        let keys: Vec<_> = (0..n).map(|id| derive_key(b"master secret", id)).collect();
        Keys::new(&keys).unwrap()
    }

    fn data(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i / 7 % 251) as u8).collect()
    }

    fn seal_all(mut sealer: Sealer, plain: &[u8]) -> Vec<Vec<u8>> {
        let mut blocks: Vec<_> = plain.chunks(B).map(|b| sealer.seal(b).unwrap()).collect();
        if plain.is_empty() {
            blocks.push(sealer.seal(plain).unwrap());
        }
        blocks
    }

    fn put(keys: &Keys, object_name: &str, plain: &[u8]) -> Vec<Vec<u8>> {
        seal_all(Sealer::for_put(keys, object_name, plain.len() as u64).unwrap(), plain)
    }

    fn multipart(keys: &Keys, id: &UploadId, part_size: usize, plain: &[u8]) -> Vec<Vec<u8>> {
        let sealed = plain.chunks(part_size).zip(1..).map(|(plain, part)| {
            let sealer = Sealer::for_part(keys, NAME, id, part, plain.len() as u64).unwrap();
            seal_all(sealer, plain)
        });
        sealed.flatten().collect()
    }

    /// Reads an object as a bucket would serve it.
    fn open(keys: &Keys, object_name: &str, blocks: &[Vec<u8>]) -> Result<Vec<u8>, Error> {
        let stored = blocks.concat();
        let mut chunks = stored.chunks(STORED_BLOCK as usize);
        let first = chunks.next().unwrap_or_default();
        let (opener, mut plain) = Opener::first(keys, object_name, stored.len() as u64, first)?;
        for (block, i) in chunks.zip(1..) {
            plain.extend(opener.open(keys, i, block)?);
        }
        assert_eq!(plain.len() as u64, opener.size());
        Ok(plain)
    }

    #[test]
    fn sizes_round_trip() {
        assert_eq!(OVERHEAD, 67);
        for plain in (0..3 * BLOCK + 2).chain([5 << 30, (5 << 30) + 1]) {
            assert_eq!(plain_size(stored_size(plain).unwrap()), Ok(plain));
        }
        let part = 5 << 20;
        for last in [1, BLOCK, BLOCK + 1, part - 1, part] {
            for n in [1, 2, 9_999] {
                let stored = n * stored_size(part).unwrap() + stored_size(last).unwrap();
                assert_eq!(plain_size(stored), Ok(n * part + last));
            }
        }
        assert!(stored_size(u64::MAX).is_err());
        for bad in [0, 1, 66, BLOCK + 68, BLOCK + 2 * OVERHEAD] {
            assert!(plain_size(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn objects_round_trip() {
        let keys = keys(1);
        for size in [0, 1, B - 1, B, B + 1, 3 * B + 5] {
            let plain = data(size);
            assert_eq!(open(&keys, NAME, &put(&keys, NAME, &plain)).unwrap(), plain);
        }
        for size in [1, 2 * B, 2 * B + 1, 4 * B, 5 * B + 9] {
            let plain = data(size);
            assert_eq!(
                open(&keys, NAME, &multipart(&keys, &UploadId::new("id"), 2 * B, &plain)).unwrap(),
                plain
            );
        }
    }

    #[test]
    fn blocks_open_on_their_own() {
        let keys = keys(1);
        let plain = data(5 * B + 9);
        let blocks = multipart(&keys, &UploadId::new("id"), 2 * B, &plain);
        let stored = blocks.concat().len() as u64;
        let (opener, _) = Opener::first(&keys, NAME, stored, &blocks[0]).unwrap();
        for i in (0..6).rev() {
            let expected = &plain[i * B..plain.len().min((i + 1) * B)];
            assert_eq!(opener.open(&keys, i as u64, &blocks[i]).unwrap(), expected);
        }
        assert!(opener.open(&keys, 6, &blocks[5]).is_err());
    }

    #[test]
    fn moved_blocks_fail() {
        let keys = keys(1);
        // Parts of two blocks: 0 1 | 2 3 | 4 5.
        let blocks = multipart(&keys, &UploadId::new("id"), 2 * B, &data(6 * B));
        let old = multipart(&keys, &UploadId::new("old"), 2 * B, &data(6 * B));
        for i in 0..6 {
            for j in 0..6 {
                let mut moved = blocks.clone();
                moved[i] = blocks[j].clone();
                assert_eq!(open(&keys, NAME, &moved).is_ok(), i == j, "{j} at {i}");
            }
            let mut spliced = blocks.clone();
            spliced[i] = old[i].clone();
            assert!(open(&keys, NAME, &spliced).is_err(), "old {i}");
        }
        let swapped = [&blocks[2..4], &blocks[..2], &blocks[4..]].concat();
        assert!(open(&keys, NAME, &swapped).is_err());
        assert!(open(&keys, "a/other.txt", &blocks).is_err());
    }

    #[test]
    fn versions_from_puts_do_not_mix() {
        let keys = keys(1);
        let blocks = put(&keys, NAME, &data(3 * B));
        let old = put(&keys, NAME, &data(3 * B));
        for i in 0..3 {
            let mut spliced = blocks.clone();
            spliced[i] = old[i].clone();
            assert!(open(&keys, NAME, &spliced).is_err(), "old {i}");
        }
    }

    #[test]
    fn upload_ids() {
        // The bucket may give out one ID twice, and it may hold any character.
        let (a, b) = (UploadId::new("store.id"), UploadId::new("store.id"));
        assert_ne!(a.upload, b.upload);
        assert_eq!(a.store_id(), "store.id");
        assert_eq!(a.to_string().parse(), Ok(a));
        for bad in ["", "id", "id.", "id.00", &format!(".{}", "07".repeat(16))] {
            assert!(bad.parse::<UploadId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn truncation() {
        let keys = keys(1);
        let blocks = put(&keys, NAME, &data(3 * B + 5));
        for n in 0..4 {
            assert!(open(&keys, NAME, &blocks[..n]).is_err(), "{n} blocks");
        }
        let blocks = multipart(&keys, &UploadId::new("id"), 2 * B, &data(6 * B));
        for n in [1, 3, 5] {
            assert!(open(&keys, NAME, &blocks[..n]).is_err(), "{n} blocks");
        }
        // Known limit: whole trailing parts can be dropped, as no part knows if it's the last.
        assert_eq!(open(&keys, NAME, &blocks[..4]).unwrap(), data(4 * B));
    }

    #[test]
    fn part_numbers_do_not_wrap() {
        // With a false size, a bucket could otherwise serve part 1 as part 65,537.
        let keys = keys(1);
        let blocks = multipart(&keys, &UploadId::new("id"), B, &data(B));
        let stored = stored_size(65_537 * BLOCK).unwrap();
        let (opener, _) = Opener::first(&keys, NAME, stored, &blocks[0]).unwrap();
        assert_eq!(opener.open(&keys, 65_536, &blocks[0]), Err(Error("too many parts")));
    }

    #[test]
    fn part_sizes() {
        for good in [&[0][..], &[5], &[BLOCK, 1], &[BLOCK, BLOCK], &[2 * BLOCK, 2 * BLOCK, BLOCK]] {
            assert_eq!(check_parts(good), Ok(()), "{good:?}");
        }
        let odd = BLOCK + 1;
        for bad in [&[][..], &[0, 1], &[odd, 1], &[BLOCK, 0], &[BLOCK, odd], &[2 * BLOCK, BLOCK, 1]]
        {
            assert!(check_parts(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn keys_rotate() {
        let plain = data(3 * B);
        let old = put(&keys(1), NAME, &plain);
        let new = put(&keys(2), NAME, &plain);
        assert_eq!((old[0][0], new[0][0]), (0, 1));
        assert_eq!(open(&keys(2), NAME, &old).unwrap(), plain);
        assert_eq!(open(&keys(1), NAME, &new), Err(Error("unknown seal key")));

        // An upload can span a rotation.
        let id = UploadId::new("id");
        let mut mixed = multipart(&keys(1), &id, B, &plain);
        mixed[1] = multipart(&keys(2), &id, B, &plain).remove(1);
        assert_eq!(open(&keys(2), NAME, &mixed).unwrap(), plain);
    }

    #[test]
    fn bad_input_is_refused() {
        let keys = keys(1);
        let id = UploadId::new("id");
        assert!(Sealer::for_part(&keys, NAME, &id, 0, 1).is_err());
        assert!(Sealer::for_part(&keys, NAME, &id, MAX_PART + 1, 1).is_err());
        assert!(Sealer::for_part(&keys, NAME, &id, 1, 0).is_ok());
        assert!(Sealer::for_part(&keys, NAME, &id, 2, 0).is_err());
        let max = plain_size(MAX_STORED_PART).unwrap();
        assert!(Sealer::for_put(&keys, NAME, max).is_ok());
        assert!(Sealer::for_put(&keys, NAME, max + 1).is_err());
        let mut sealer = Sealer::for_put(&keys, NAME, BLOCK + 1).unwrap();
        assert!(sealer.seal(b"short").is_err());
        sealer.seal(&data(B)).unwrap();
        assert!(sealer.seal(b"xx").is_err());
        sealer.seal(b"x").unwrap();
        assert!(sealer.seal(b"").is_err());
        assert!(open(&keys, NAME, &[b"not one of ours".to_vec()]).is_err());
        // An unaligned part, which Complete should have refused.
        let unaligned = multipart(&keys, &UploadId::new("id"), B + 1, &data(2 * B + 2));
        assert_eq!(open(&keys, NAME, &unaligned), Err(Error("unaligned part")));
    }
}
