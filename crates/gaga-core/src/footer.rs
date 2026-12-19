use crate::{ByteSource, Error, ErrorKind, Result};

const MIN_OBJECT_SIZE: u64 = 136;

pub(crate) fn check_object_len(len: u64) -> Result<()> {
    if len < MIN_OBJECT_SIZE {
        return Err(Error::new(
            ErrorKind::Malformed,
            "check minimum object size",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObjectKind {
    Archive,
    ExternalIndex,
}

#[derive(Clone, Copy, Debug)]
pub struct ReadOptions {
    /// Local cap on the encoded root, independent of the v1 size constraints.
    pub max_root_bytes: u64,
    /// Total decoded bytes per read or full validation.
    pub max_output_bytes: u64,
    /// Cumulative directory path bytes retained during full validation.
    pub max_directory_bytes: u64,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self::new(64 << 20)
    }
}

impl ReadOptions {
    pub const fn new(max_root_bytes: u64) -> Self {
        Self {
            max_root_bytes,
            max_output_bytes: 16 << 40,
            max_directory_bytes: 64 << 20,
        }
    }
}

/// A structurally checked v1 footer. The root digest still needs verification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Footer {
    pub index_size: u64,
    pub root_size: u64,
    pub root_digest: [u8; 32],
}

impl Footer {
    pub const SIZE: usize = 64;

    /// Read only the footer. Never allocate or request the declared root here.
    pub fn read(
        source: &(impl ByteSource + ?Sized),
        kind: ObjectKind,
        options: ReadOptions,
    ) -> Result<Self> {
        let len = source.byte_len();
        check_object_len(len)?;
        let mut bytes = [0; Self::SIZE];
        source.read_exact_at(len - Self::SIZE as u64, &mut bytes)?;
        Self::parse(&bytes, len, kind, options)
    }

    /// Apply section 6.1 step 1 to a footer already fetched in a suffix read.
    pub fn parse(
        bytes: &[u8; Self::SIZE],
        object_len: u64,
        kind: ObjectKind,
        options: ReadOptions,
    ) -> Result<Self> {
        check_object_len(object_len)?;
        if &bytes[..8] != b"GAGFOOT\0" {
            return Err(Error::new(ErrorKind::Malformed, "check footer magic"));
        }
        if bytes[8..12] != 1u32.to_le_bytes() {
            return Err(Error::new(ErrorKind::Unsupported, "check footer version"));
        }
        if bytes[12..16] != [0; 4] {
            return Err(Error::new(
                ErrorKind::Malformed,
                "check footer reserved field",
            ));
        }

        let index_size = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let root_size = u64::from_le_bytes(bytes[24..32].try_into().unwrap());
        let fits = match kind {
            ObjectKind::Archive => object_len
                .checked_sub(index_size)
                .is_some_and(|base| base >= 32),
            ObjectKind::ExternalIndex => index_size == object_len,
        };
        if !fits || index_size < MIN_OBJECT_SIZE {
            return Err(Error::new(ErrorKind::Malformed, "check index size"));
        }
        // Exclude the index magic and footer. SHA-256 inputs must be < 2^61 bytes.
        if !(64..=index_size - 72).contains(&root_size) || root_size >= 1 << 61 {
            return Err(Error::new(ErrorKind::Malformed, "check root size"));
        }
        if root_size > options.max_root_bytes {
            return Err(Error::new(
                ErrorKind::ResourceLimit,
                "check root byte limit",
            ));
        }
        Ok(Self {
            index_size,
            root_size,
            root_digest: bytes[32..].try_into().unwrap(),
        })
    }
}
