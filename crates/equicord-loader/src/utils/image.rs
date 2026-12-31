use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::BuildHasherDefault;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use iced_x86::{Code, Decoder, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind, Register};
use twox_hash::XxHash64;

use crate::utils::arm64::{self, Addressing, Ins};
use crate::utils::sys;

fn path_separator(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

fn path_ends_with_file(path: &[u8], file: &[u8]) -> bool {
    let Some(offset) = path.len().checked_sub(file.len()) else {
        return false;
    };
    let (before, name) = path.split_at(offset);
    before.last().is_none_or(|&byte| path_separator(byte))
        && name
            .iter()
            .zip(file)
            .all(|(&have, &want)| have == want || path_separator(have) && path_separator(want))
}

pub(crate) fn byte_store_ends_at(ins: &Instruction, hit: usize, displacement: usize) -> bool {
    ins.mnemonic() == Mnemonic::Mov
        && ins.op0_kind() == OpKind::Memory
        && ins.memory_size() == MemorySize::UInt8
        && !matches!(ins.memory_base(), Register::RBP | Register::RSP)
        && ins.memory_displacement64() as usize == displacement
        && ins.next_ip() as usize == hit + 4
}

pub struct Image {
    pub base: usize,
    pub size: usize,
    mapped: Vec<(usize, usize)>,
    literals: Vec<(usize, usize)>,
    read_only_literals: Vec<(usize, usize)>,
    pointers: Vec<(usize, usize)>,
    read_only_pointers: Vec<(usize, usize)>,
    filter_host_literals: bool,
    code: Option<(usize, usize)>,
    unwind: Option<(usize, usize)>,
    data_in_code: Option<(usize, usize)>,
    pub arm64: bool,
    build: Result<Build, Uncached>,
    index: Arc<Index>,
}

#[derive(Default)]
struct Index {
    calls: Mutex<Option<Arc<Vec<u64>>>>,
    loads: Mutex<Option<Arc<Vec<u64>>>>,
    indirect: Mutex<Option<Arc<Vec<u64>>>>,
    functions: Mutex<Option<Arc<Vec<u32>>>>,
    location_columns: Mutex<Option<Arc<Vec<u64>>>>,
    pointer_slots: Mutex<Option<Arc<Vec<u64>>>>,
    literal_filter: Mutex<Option<LiteralFilter>>,
    darwin_chkstk: OnceLock<Option<usize>>,
    answers: Mutex<Answers>,
}

#[derive(Clone, Copy)]
struct Build {
    stamp: u32,
    size: u32,
    checksum: u32,
}

impl Build {
    fn folded(id: &[u8]) -> Build {
        let mut words = [0u32; 3];
        for (i, chunk) in id.chunks(4).enumerate() {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            words[i % 3] ^= u32::from_le_bytes(word);
        }
        let [stamp, size, checksum] = words;
        Build { stamp, size, checksum }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Query {
    Find(Vec<u8>),
    Pointed(u32, Vec<u8>),
    Code(Vec<u8>),
    Lea(u32),
    Call(u32),
    Column(u32, Vec<u8>),
    File(Vec<u8>),
    Indirect(u32),
    CallsOver(u32, u32),
    CallersOver(u32, u32),
    LiteralSlice(Vec<u8>),
    ByteStore(u32),
    PointerSlot(u32),
    RelativeSlot(u32),
    Arm64Word(u32, u32),
    Arm64WordPair(u32, u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    Call,
    CallOrJump,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum X86Jumps {
    Skipped,
    Rel32,
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slots {
    Skipped,
    InImage,
    InCode,
    Unchecked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct X86Rule {
    pub jumps: X86Jumps,
    pub slots: Slots,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm64Jumps {
    Skipped,
    Counted,
    EndWalkOutside,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm64Thunks {
    Kept,
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    LookedThrough,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arm64Rule {
    pub jumps: Arm64Jumps,
    pub thunks: Arm64Thunks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    Nothing,
    SmallCallees,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Own {
    Kept,
    Dropped(Follow),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Body,
    FirstReturn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Callees {
    pub x86: X86Rule,
    pub arm64: Arm64Rule,
    pub own: Own,
    pub reach: Reach,
}

impl Callees {
    pub const DIRECT: Callees = Callees {
        x86: X86Rule {
            jumps: X86Jumps::Rel32,
            slots: Slots::Skipped,
        },
        arm64: Arm64Rule {
            jumps: Arm64Jumps::Counted,
            thunks: Arm64Thunks::Kept,
        },
        own: Own::Kept,
        reach: Reach::Body,
    };
    pub const OUTSIDE_DIRECT: Callees = Callees {
        own: Own::Dropped(Follow::Nothing),
        ..Callees::DIRECT
    };
    pub const CALLS: Callees = Callees {
        x86: X86Rule {
            jumps: X86Jumps::Skipped,
            slots: Slots::InImage,
        },
        ..Callees::DIRECT
    };
    pub const DIRECT_AND_SLOT_CALLS: Callees = Callees {
        x86: X86Rule {
            slots: Slots::InImage,
            ..Callees::DIRECT.x86
        },
        ..Callees::DIRECT
    };
    pub const CODE_CALLS: Callees = Callees {
        x86: X86Rule {
            slots: Slots::InCode,
            ..Callees::CALLS.x86
        },
        ..Callees::CALLS
    };
}

const ARM64_THUNK_MAX_BYTES: usize = 48;
pub const SMALL_CALLEE_MAX_BYTES: usize = 0x40;
const SLOT_RVA_MASK: u64 = 0x000f_ffff_ffff;

#[derive(Debug, PartialEq)]
pub enum Bounded {
    Within(Vec<usize>),
    Over,
}

#[derive(Clone, Copy)]
enum Reference {
    Load,
    Call,
    Indirect,
}

#[derive(Clone, Copy)]
enum ReferenceLimit {
    All,
    First(usize),
    Proof(usize),
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<XxHash64>>;

struct Answer {
    hits: Vec<u32>,
    used: bool,
    saved: bool,
}

#[derive(Clone)]
enum ResolvedProof {
    Bytes {
        in_code: bool,
        rva: u32,
        len: u8,
        bytes: [u8; 16],
    },
    Pointer {
        rva: u32,
        target_rva: u32,
    },
}

#[derive(Clone)]
enum ResolvedPayload {
    Ok { words: Vec<u64>, bytes: Vec<u8> },
    Err(String),
}

#[derive(Clone)]
struct ResolvedEntry {
    proofs: Vec<ResolvedProof>,
    payload: ResolvedPayload,
    used: bool,
    saved: bool,
}

#[derive(Default)]
struct Answers {
    known: FastMap<Query, Answer>,
    resolved: FastMap<String, ResolvedEntry>,
    changed: bool,
}

/// Encodes a locator's output alongside live-byte proofs inside the host image.
pub struct ResolvedWriter<'a> {
    image: &'a Image,
    proofs: Vec<ResolvedProof>,
    words: Vec<u64>,
    bytes: Vec<u8>,
    valid: bool,
}

impl<'a> ResolvedWriter<'a> {
    fn record_proof(&mut self, addr: usize, in_code: bool, max_len: usize) -> Option<u32> {
        let rva = addr.checked_sub(self.image.base)?;
        if rva >= self.image.size {
            self.valid = false;
            return None;
        }
        let rva = u32::try_from(rva).ok()?;
        let bound_end = if in_code {
            let (cs, ce) = self.image.code?;
            if addr < self.image.base + cs || addr >= self.image.base + ce {
                self.valid = false;
                return None;
            }
            self.image.base + ce
        } else {
            self.image.base + self.image.size
        };
        let len = max_len.min(bound_end - addr);
        if len < 4 {
            self.valid = false;
            return None;
        }
        let Some(live) = self.image.read(addr, len) else {
            self.valid = false;
            return None;
        };
        let proof = if !in_code
            && let Some(&word) = live.first_chunk::<8>()
            && let Some(target_rva) = usize::from_le_bytes(word)
                .checked_sub(self.image.base)
                .filter(|&target| target < self.image.size)
                .and_then(|target| u32::try_from(target).ok())
        {
            ResolvedProof::Pointer { rva, target_rva }
        } else {
            let mut bytes = [0u8; 16];
            bytes[..len].copy_from_slice(live);
            ResolvedProof::Bytes {
                in_code,
                rva,
                len: len as u8,
                bytes,
            }
        };
        let already = self.proofs.iter().any(|existing| match (existing, &proof) {
            (
                ResolvedProof::Bytes {
                    in_code: a_code,
                    rva: a_rva,
                    ..
                },
                ResolvedProof::Bytes {
                    in_code: b_code,
                    rva: b_rva,
                    ..
                },
            ) => a_code == b_code && a_rva == b_rva,
            (ResolvedProof::Pointer { rva: a_rva, .. }, ResolvedProof::Pointer { rva: b_rva, .. }) => a_rva == b_rva,
            _ => false,
        });
        if !already {
            if self.proofs.len() >= RESOLVED_PROOFS_MAX {
                self.valid = false;
                return None;
            }
            self.proofs.push(proof);
        }
        Some(rva)
    }

    pub fn code(&mut self, addr: usize) {
        if let Some(rva) = self.record_proof(addr, true, 16) {
            self.words.push(u64::from(rva));
        } else {
            self.valid = false;
        }
    }

    pub fn opt_code(&mut self, addr: Option<usize>) {
        match addr {
            Some(addr) => {
                self.words.push(1);
                self.code(addr);
            }
            None => self.words.push(0),
        }
    }

    pub fn code_slice(&mut self, addrs: &[usize]) {
        self.words.push(addrs.len() as u64);
        for &addr in addrs {
            self.code(addr);
        }
    }

    pub fn addr(&mut self, addr: usize) {
        if let Some(rva) = self.record_proof(addr, false, 8) {
            self.words.push(u64::from(rva));
        } else {
            self.valid = false;
        }
    }

    #[allow(dead_code)]
    pub fn opt_addr(&mut self, addr: Option<usize>) {
        match addr {
            Some(addr) => {
                self.words.push(1);
                self.addr(addr);
            }
            None => self.words.push(0),
        }
    }

    #[allow(dead_code)]
    pub fn proof_code(&mut self, addr: usize) {
        if self.record_proof(addr, true, 16).is_none() {
            self.valid = false;
        }
    }

    pub fn usize(&mut self, value: usize) {
        self.words.push(value as u64);
    }

    pub fn opt_usize(&mut self, value: Option<usize>) {
        match value {
            Some(value) => {
                self.words.push(1);
                self.words.push(value as u64);
            }
            None => self.words.push(0),
        }
    }

    #[allow(dead_code)]
    pub fn i64(&mut self, value: i64) {
        self.words.push(value as u64);
    }

    pub fn bool(&mut self, value: bool) {
        self.words.push(u64::from(value));
    }

    pub fn bytes(&mut self, data: &[u8]) {
        if self.bytes.len().saturating_add(data.len()) > ANSWER_NEEDLE_MAX {
            self.valid = false;
            return;
        }
        self.words.push(data.len() as u64);
        self.bytes.extend_from_slice(data);
    }

    #[allow(dead_code)]
    pub fn str(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }
}

/// Decodes a verified locator entry from the cache.
pub struct ResolvedReader<'a> {
    image: &'a Image,
    proofs: &'a [ResolvedProof],
    words: &'a [u64],
    bytes: &'a [u8],
}

impl<'a> ResolvedReader<'a> {
    fn next_word(&mut self) -> Option<u64> {
        let (&first, rest) = self.words.split_first()?;
        self.words = rest;
        Some(first)
    }

    fn address(&mut self, code: bool) -> Option<usize> {
        let rva = u32::try_from(self.next_word()?).ok()?;
        self.proofs.iter().find(|proof| match **proof {
            ResolvedProof::Bytes { in_code, rva: at, .. } => in_code == code && at == rva,
            ResolvedProof::Pointer { rva: at, .. } => !code && at == rva,
        })?;
        self.image.base.checked_add(rva as usize)
    }

    pub fn code(&mut self) -> Option<usize> {
        self.address(true)
    }

    pub fn opt_code(&mut self) -> Option<Option<usize>> {
        match self.next_word()? {
            0 => Some(None),
            1 => Some(Some(self.code()?)),
            _ => None,
        }
    }

    pub fn count(&mut self) -> Option<usize> {
        let len = self.usize()?;
        (len <= self.words.len()).then_some(len)
    }

    pub fn code_slice(&mut self) -> Option<Vec<usize>> {
        let len = self.count()?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.code()?);
        }
        Some(out)
    }

    pub fn addr(&mut self) -> Option<usize> {
        self.address(false)
    }

    #[allow(dead_code)]
    pub fn opt_addr(&mut self) -> Option<Option<usize>> {
        match self.next_word()? {
            0 => Some(None),
            1 => Some(Some(self.addr()?)),
            _ => None,
        }
    }

    pub fn usize(&mut self) -> Option<usize> {
        usize::try_from(self.next_word()?).ok()
    }

    pub fn opt_usize(&mut self) -> Option<Option<usize>> {
        match self.next_word()? {
            0 => Some(None),
            1 => Some(Some(self.usize()?)),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn i64(&mut self) -> Option<i64> {
        Some(self.next_word()? as i64)
    }

    pub fn bool(&mut self) -> Option<bool> {
        match self.next_word()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    pub fn bytes(&mut self) -> Option<Vec<u8>> {
        let len = usize::try_from(self.next_word()?).ok()?;
        let (taken, rest) = self.bytes.split_at_checked(len)?;
        self.bytes = rest;
        Some(taken.to_vec())
    }

    #[allow(dead_code)]
    pub fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }

    fn is_finished(&self) -> bool {
        self.words.is_empty() && self.bytes.is_empty()
    }
}

#[derive(Debug, PartialEq)]
pub struct MalformedAnswers;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildIdError {
    Unreadable,
    BadProgramHeaders { entry_size: usize },
    NoBuildId,
    EmptyBuildId,
}

impl fmt::Display for BuildIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildIdError::Unreadable => write!(f, "its program headers or notes run past the mapped image"),
            BuildIdError::BadProgramHeaders { entry_size } => {
                write!(f, "its program headers are {entry_size} bytes each, too small to read")
            }
            BuildIdError::NoBuildId => write!(f, "it has no GNU build-id note"),
            BuildIdError::EmptyBuildId => write!(f, "its GNU build-id note is empty"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uncached {
    NotLoaded,
    UnknownFormat,
    PeHeaderUnreadable,
    PeMachine(usize),
    Elf(BuildIdError),
    NoMachoUuid,
}

impl fmt::Display for Uncached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Uncached::NotLoaded => write!(f, "the image was not read from a loaded module"),
            Uncached::UnknownFormat => write!(f, "the image is not PE, ELF or Mach-O"),
            Uncached::PeHeaderUnreadable => write!(f, "the PE header has no readable timestamp, size and checksum"),
            Uncached::PeMachine(machine) => write!(f, "PE machine {machine:#06x} is neither x86-64 nor arm64"),
            Uncached::Elf(error) => write!(f, "the ELF image has no build id, {error}"),
            Uncached::NoMachoUuid => write!(f, "the Mach-O image has no readable LC_UUID"),
        }
    }
}

const ANSWERS_MAGIC: &[u8; 5] = b"EQLA\x01";
const ANSWERS_MAX: usize = 8192;
const ANSWER_NEEDLE_MAX: usize = 4096;
const RESOLVED_PROOFS_MAX: usize = 64;
const RESOLVED_WORDS_MAX: usize = 256;
const SEARCH_RULES: u32 = {
    let source = include_bytes!("image.rs");
    let (mut hash, mut at) = (0x811c_9dc5u32, 0);
    while at < source.len() {
        hash = (hash ^ source[at] as u32).wrapping_mul(0x0100_0193);
        at += 1;
    }
    hash
};
const ANSWER_HITS_MAX: usize = 1 << 16;

fn loader_fingerprint() -> u64 {
    XxHash64::oneshot(
        u64::from(SEARCH_RULES),
        concat!(
            env!("CARGO_PKG_VERSION"),
            ":",
            env!("EQUICORD_GIT_HASH"),
            ":",
            env!("EQUICORD_BUILD_TIMESTAMP"),
        )
        .as_bytes(),
    )
}

/// The unsigned little-endian integer in `bytes[at..at + len]`, or None when the range is out of bounds.
pub fn little_endian(bytes: &[u8], at: usize, len: usize) -> Option<usize> {
    Some(
        bytes
            .get(at..at.checked_add(len)?)?
            .iter()
            .rev()
            .fold(0, |value, &byte| value << 8 | byte as usize),
    )
}

static INDEXES: Mutex<Vec<(usize, usize, Weak<Index>)>> = Mutex::new(Vec::new());

const LITERAL_BLOCK_BYTES: usize = 16 * 1024;
const LITERAL_PREFIX_BYTES: usize = 64;
const LITERAL_FILTER_WORDS: usize = 64;

struct LiteralBlock {
    grams: [u64; LITERAL_FILTER_WORDS],
    changed: bool,
}

struct LiteralRangeFilter {
    base: usize,
    len: usize,
    blocks: Vec<LiteralBlock>,
}

struct LiteralFilter {
    ranges: Vec<LiteralRangeFilter>,
}

impl LiteralFilter {
    fn gram(bytes: &[u8]) -> Option<usize> {
        let [a, b, c] = *bytes.first_chunk::<3>()?;
        if !(b' '..=b'~').contains(&a) || !(b' '..=b'~').contains(&b) || !(b' '..=b'~').contains(&c) {
            return None;
        }
        Some(Self::gram_key(a, b, c))
    }

    #[inline]
    fn gram_key(a: u8, b: u8, c: u8) -> usize {
        Self::gram_key_u24(u32::from_le_bytes([a, b, c, 0]))
    }

    #[inline]
    fn gram_key_u24(triple: u32) -> usize {
        let shift = 32 - (LITERAL_FILTER_WORDS * 64).ilog2();
        (triple.wrapping_mul(0x9e37_79b1) >> shift) as usize
    }

    #[inline]
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn record_chunk_triples(chunk: u128, mut triples: u32, grams: &mut [u64; LITERAL_FILTER_WORDS]) {
        if triples == 0x3fff {
            let mut v = chunk;
            for _ in 0..14 {
                let key = Self::gram_key_u24((v as u32) & 0x00ff_ffff);
                grams[key / 64] |= 1u64 << (key % 64);
                v >>= 8;
            }
            return;
        }
        while triples != 0 {
            let bit = triples.trailing_zeros();
            let key = Self::gram_key_u24(((chunk >> (bit * 8)) as u32) & 0x00ff_ffff);
            grams[key / 64] |= 1u64 << (key % 64);
            triples &= triples - 1;
        }
    }

    fn fill_grams(bytes: &[u8], grams: &mut [u64; LITERAL_FILTER_WORDS]) {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let start = Self::fill_gram_blocks(bytes, grams);
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let start = 0;
        for key in bytes[start..].windows(3).filter_map(Self::gram) {
            grams[key / 64] |= 1u64 << (key % 64);
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn fill_gram_blocks(bytes: &[u8], grams: &mut [u64; LITERAL_FILTER_WORDS]) -> usize {
        use std::arch::x86_64::{_mm_and_si128, _mm_cmpgt_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8};

        let mut start = 0;
        while start + 16 <= bytes.len() {
            // SAFETY: x86-64 supports SSE2 and the loop leaves all sixteen bytes in bounds.
            let printable = unsafe {
                let input = _mm_loadu_si128(bytes.as_ptr().add(start).cast());
                let lower = _mm_cmpgt_epi8(input, _mm_set1_epi8(31));
                let upper = _mm_cmpgt_epi8(_mm_set1_epi8(127), input);
                _mm_movemask_epi8(_mm_and_si128(lower, upper)) as u32
            };
            let triples = printable & (printable >> 1) & (printable >> 2);
            if triples != 0
                && let Some(&window) = bytes[start..].first_chunk::<16>()
            {
                Self::record_chunk_triples(u128::from_le_bytes(window), triples, grams);
            }
            // The next load starts at the first possible gram crossing this load's end.
            start += 14;
        }
        start
    }

    #[cfg(target_arch = "aarch64")]
    fn fill_gram_blocks(bytes: &[u8], grams: &mut [u64; LITERAL_FILTER_WORDS]) -> usize {
        use std::arch::aarch64::{
            vaddv_u8, vandq_u8, vcleq_u8, vdupq_n_u8, vget_high_u8, vget_low_u8, vld1q_u8, vsubq_u8,
        };

        const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
        // SAFETY: aarch64 always supports NEON and WEIGHTS is 16 bytes.
        let (lo_bound, span_bound, weights) =
            unsafe { (vdupq_n_u8(b' '), vdupq_n_u8(b'~' - b' '), vld1q_u8(WEIGHTS.as_ptr())) };
        let mut start = 0;
        while start + 16 <= bytes.len() {
            // SAFETY: aarch64 supports NEON and the loop leaves all sixteen bytes in bounds.
            let printable = unsafe {
                let input = vld1q_u8(bytes.as_ptr().add(start));
                let mask = vcleq_u8(vsubq_u8(input, lo_bound), span_bound);
                let weighted = vandq_u8(mask, weights);
                let lo = vaddv_u8(vget_low_u8(weighted)) as u32;
                let hi = vaddv_u8(vget_high_u8(weighted)) as u32;
                lo | (hi << 8)
            };
            let triples = printable & (printable >> 1) & (printable >> 2);
            if triples != 0
                && let Some(&window) = bytes[start..].first_chunk::<16>()
            {
                Self::record_chunk_triples(u128::from_le_bytes(window), triples, grams);
            }
            // The next load starts at the first possible gram crossing this load's end.
            start += 14;
        }
        start
    }

    fn build<'a>(slices: impl Iterator<Item = (usize, &'a [u8])>) -> Self {
        let ranges = slices
            .map(|(base, bytes)| {
                let blocks = (0..bytes.len())
                    .step_by(LITERAL_BLOCK_BYTES)
                    .map(|start| {
                        // Prefix grams for matches starting at the end of this block can extend into the next one.
                        let end = (start + LITERAL_BLOCK_BYTES + LITERAL_PREFIX_BYTES).min(bytes.len());
                        let mut block = LiteralBlock {
                            grams: [0; LITERAL_FILTER_WORDS],
                            changed: false,
                        };
                        Self::fill_grams(&bytes[start..end], &mut block.grams);
                        block
                    })
                    .collect();
                LiteralRangeFilter {
                    base,
                    len: bytes.len(),
                    blocks,
                }
            })
            .collect();
        Self { ranges }
    }

    fn invalidate(&mut self, addr: usize, end: usize) {
        for range in &mut self.ranges {
            let from = addr.max(range.base);
            let end = end.min(range.base + range.len);
            if from < end {
                let first = (from - range.base).saturating_sub(LITERAL_PREFIX_BYTES) / LITERAL_BLOCK_BYTES;
                let last = (end - range.base - 1) / LITERAL_BLOCK_BYTES;
                for block in &mut range.blocks[first..=last] {
                    block.changed = true;
                }
            }
        }
    }

    fn search(
        &self,
        base: usize,
        data: &[u8],
        finder: &memchr::memmem::Finder<'_>,
        needle_len: usize,
        keys: &[usize],
        out: &mut Vec<usize>,
    ) -> bool {
        let Some(range) = self.ranges.iter().find(|r| r.base == base && r.len == data.len()) else {
            return false;
        };
        for (i, block) in range.blocks.iter().enumerate() {
            if !block.changed
                && keys
                    .iter()
                    .any(|&key| block.grams[key / 64] & (1u64 << (key % 64)) == 0)
            {
                continue;
            }
            let start = i * LITERAL_BLOCK_BYTES;
            let len = LITERAL_BLOCK_BYTES.min(data.len() - start);
            let end = (start + len + needle_len - 1).min(data.len());
            find_in_slice(finder, range.base + start, &data[start..end], len, out);
        }
        true
    }
}

static LITERAL_WRITES: Mutex<()> = Mutex::new(());

pub(super) fn with_literal_write(addr: usize, len: usize, write: impl FnOnce()) {
    // A filter built after a write begins must see the bytes after the write completes.
    let _writes = LITERAL_WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    let indexes = INDEXES.lock().unwrap_or_else(PoisonError::into_inner);
    let end = addr.saturating_add(len);
    for (base, size, index) in indexes.iter() {
        if *base < end
            && addr < base.saturating_add(*size)
            && let Some(index) = index.upgrade()
            && let Some(filter) = index
                .literal_filter
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
        {
            filter.invalidate(addr, end);
        }
    }
    drop(indexes);
    write();
}

/// Stable 3-pass (11+11+10 bit) LSD radix sort on the upper 32 bits of each packed
/// `(key << 32) | site` entry, with all pass histograms fused into a single initial read.
/// Preserves the input order of entries sharing a key; callers feeding non-decreasing `site`
/// values get exact full-`u64` ascending order in linear time.
fn radix_sort_by_high32(entries: &mut Vec<u64>) {
    if entries.len() < 1024 {
        entries.sort_unstable();
        return;
    }
    let first = (entries[0] >> 32) as u32;
    let mut diff = 0u32;
    let mut c0 = [0usize; 2048];
    let mut c1 = [0usize; 2048];
    let mut c2 = [0usize; 1024];
    for &entry in entries.iter() {
        let key = (entry >> 32) as u32;
        diff |= first ^ key;
        c0[(key & 0x7ff) as usize] += 1;
        c1[((key >> 11) & 0x7ff) as usize] += 1;
        c2[(key >> 22) as usize] += 1;
    }
    if diff == 0 {
        return;
    }
    let mut scratch = vec![0u64; entries.len()];
    let mut src_is_entries = true;
    let passes: [(&mut [usize], u32, usize); 3] = [(&mut c0, 0, 0x7ff), (&mut c1, 11, 0x7ff), (&mut c2, 22, 0x3ff)];
    for (counts, shift, mask) in passes {
        if ((diff >> shift) as usize) & mask == 0 {
            continue;
        }
        let mut offset = 0usize;
        for count in counts.iter_mut() {
            let n = *count;
            *count = offset;
            offset += n;
        }
        let (src, dst) = if src_is_entries {
            (entries.as_slice(), scratch.as_mut_slice())
        } else {
            (scratch.as_slice(), entries.as_mut_slice())
        };
        for &entry in src {
            let bucket = ((entry >> (32 + shift)) as usize) & mask;
            let pos = counts[bucket];
            counts[bucket] = pos + 1;
            dst[pos] = entry;
        }
        src_is_entries = !src_is_entries;
    }
    if !src_is_entries {
        std::mem::swap(entries, &mut scratch);
    }
}

/// Vectorized scan of 32-bit little-endian arm64 words in `bytes` where `word & mask == value`.
fn scan_arm64_masked_words(base: usize, bytes: &[u8], mask: u32, value: u32, mut found: impl FnMut(usize)) {
    let words = bytes.as_chunks::<4>().0;
    #[cfg(target_arch = "aarch64")]
    let start = {
        use std::arch::aarch64::{
            vandq_u32, vceqq_u32, vdupq_n_u32, vld1q_u8, vmaxvq_u32, vorrq_u32, vreinterpretq_u32_u8,
        };
        let mut i = 0usize;
        let ptr = bytes.as_ptr();
        // SAFETY: aarch64 always supports NEON; `vld1q_u8` accepts arbitrary alignment and each
        // iteration reads 64 bytes (`16 * 4`) strictly within `words`.
        unsafe {
            let vmask = vdupq_n_u32(mask);
            let vval = vdupq_n_u32(value);
            while i + 16 <= words.len() {
                let p = ptr.add(i * 4);
                let w0 = vreinterpretq_u32_u8(vld1q_u8(p));
                let w1 = vreinterpretq_u32_u8(vld1q_u8(p.add(16)));
                let w2 = vreinterpretq_u32_u8(vld1q_u8(p.add(32)));
                let w3 = vreinterpretq_u32_u8(vld1q_u8(p.add(48)));
                let c0 = vceqq_u32(vandq_u32(w0, vmask), vval);
                let c1 = vceqq_u32(vandq_u32(w1, vmask), vval);
                let c2 = vceqq_u32(vandq_u32(w2, vmask), vval);
                let c3 = vceqq_u32(vandq_u32(w3, vmask), vval);
                if vmaxvq_u32(vorrq_u32(vorrq_u32(c0, c1), vorrq_u32(c2, c3))) != 0 {
                    for (k, chunk) in words[i..i + 16].iter().enumerate() {
                        if u32::from_le_bytes(*chunk) & mask == value {
                            found(base + (i + k) * 4);
                        }
                    }
                }
                i += 16;
            }
        }
        i
    };
    #[cfg(not(target_arch = "aarch64"))]
    let start = 0usize;
    for (k, chunk) in words[start..].iter().enumerate() {
        if u32::from_le_bytes(*chunk) & mask == value {
            found(base + (start + k) * 4);
        }
    }
}

/// Vectorized scan of 32-bit little-endian arm64 words matching `value1` or optional `value2` under `mask`.
fn scan_arm64_masked_words_2(
    base: usize,
    bytes: &[u8],
    mask: u32,
    value1: u32,
    value2: Option<u32>,
    mut found: impl FnMut(usize),
) {
    let Some(value2) = value2 else {
        scan_arm64_masked_words(base, bytes, mask, value1, found);
        return;
    };
    let words = bytes.as_chunks::<4>().0;
    #[cfg(target_arch = "aarch64")]
    let start = {
        use std::arch::aarch64::{
            vandq_u32, vceqq_u32, vdupq_n_u32, vld1q_u8, vmaxvq_u32, vorrq_u32, vreinterpretq_u32_u8,
        };
        let mut i = 0usize;
        let ptr = bytes.as_ptr();
        // SAFETY: aarch64 always supports NEON; `vld1q_u8` accepts arbitrary alignment and each
        // iteration reads 64 bytes (`16 * 4`) strictly within `words`.
        unsafe {
            let vmask = vdupq_n_u32(mask);
            let vv1 = vdupq_n_u32(value1);
            let vv2 = vdupq_n_u32(value2);
            while i + 16 <= words.len() {
                let p = ptr.add(i * 4);
                let w0 = vandq_u32(vreinterpretq_u32_u8(vld1q_u8(p)), vmask);
                let w1 = vandq_u32(vreinterpretq_u32_u8(vld1q_u8(p.add(16))), vmask);
                let w2 = vandq_u32(vreinterpretq_u32_u8(vld1q_u8(p.add(32))), vmask);
                let w3 = vandq_u32(vreinterpretq_u32_u8(vld1q_u8(p.add(48))), vmask);
                let c0 = vorrq_u32(vceqq_u32(w0, vv1), vceqq_u32(w0, vv2));
                let c1 = vorrq_u32(vceqq_u32(w1, vv1), vceqq_u32(w1, vv2));
                let c2 = vorrq_u32(vceqq_u32(w2, vv1), vceqq_u32(w2, vv2));
                let c3 = vorrq_u32(vceqq_u32(w3, vv1), vceqq_u32(w3, vv2));
                if vmaxvq_u32(vorrq_u32(vorrq_u32(c0, c1), vorrq_u32(c2, c3))) != 0 {
                    for (k, chunk) in words[i..i + 16].iter().enumerate() {
                        let masked = u32::from_le_bytes(*chunk) & mask;
                        if masked == value1 || masked == value2 {
                            found(base + (i + k) * 4);
                        }
                    }
                }
                i += 16;
            }
        }
        i
    };
    #[cfg(not(target_arch = "aarch64"))]
    let start = 0usize;
    for (k, chunk) in words[start..].iter().enumerate() {
        let masked = u32::from_le_bytes(*chunk) & mask;
        if masked == value1 || masked == value2 {
            found(base + (start + k) * 4);
        }
    }
}

#[inline]
fn arm64_ldst_valid(size_bits: u32, opc: u32, simd: bool) -> bool {
    if simd {
        opc < 2 || size_bits == 0
    } else {
        !(size_bits == 3 && opc == 2)
    }
}

#[inline]
fn arm64_is_byte_store(word: u32, displacement: u32) -> bool {
    if word & 0xFFC0_0000 == 0x3900_0000 {
        ((word >> 10) & 0xfff) == displacement
    } else if word & 0xFFE0_0C00 == 0x3800_0000 {
        let imm9 = ((word >> 12) & 0x1ff) as i32;
        let offset = (imm9 << 23) >> 23;
        offset >= 0 && offset as u32 == displacement
    } else {
        false
    }
}

/// Fast-path equivalent of `(arm64_adrp_target(decode(w)), arm64_kills_adrp_reg(w, decode(w), rd))`.
#[inline]
fn arm64_adrp_step(w: u32, rd: u8, page: usize) -> (Option<usize>, bool) {
    let rn = ((w >> 5) & 31) as u8;
    let rt = (w & 31) as u8;
    let mut target = None;
    let mut is_store = false;

    if w & 0x1F80_0000 == 0x1100_0000 {
        // ADD/SUB (immediate)
        if rn == rd && (w >> 29) & 1 == 0 {
            let imm = (((w >> 10) & 0xfff) as i64) << (12 * ((w >> 22) & 1));
            let imm = if (w >> 30) & 1 == 1 { -imm } else { imm };
            target = Some(page.wrapping_add(imm as usize));
        }
        return (target, rt == rd);
    }
    if w & 0x3B00_0000 == 0x3900_0000 {
        // Unsigned-offset LDR/STR
        let simd = (w >> 26) & 1 == 1;
        let size_bits = (w >> 30) & 3;
        let opc = (w >> 22) & 3;
        if arm64_ldst_valid(size_bits, opc, simd) {
            is_store = if simd { opc & 1 == 0 } else { opc == 0 };
            if rn == rd {
                let shift = if simd && opc >= 2 { 4 } else { size_bits };
                let offset = (((w >> 10) & 0xfff) as usize) << shift;
                target = Some(page.wrapping_add(offset));
            }
        }
        return (target, rt == rd && !is_store);
    }
    if w & 0x3B20_0000 == 0x3800_0000 {
        let mode = (w >> 10) & 3;
        if mode != 2 {
            let simd = (w >> 26) & 1 == 1;
            let size_bits = (w >> 30) & 3;
            let opc = (w >> 22) & 3;
            if arm64_ldst_valid(size_bits, opc, simd) {
                is_store = if simd { opc & 1 == 0 } else { opc == 0 };
                if mode == 0 && rn == rd && (w >> 20) & 1 == 0 {
                    let offset = ((w >> 12) & 0xff) as usize;
                    target = Some(page.wrapping_add(offset));
                }
            }
            return (target, rt == rd && !is_store);
        }
    }
    if rt == rd {
        let reads = (w & 0xFF00_0010 == 0x5400_0000)
            || (w & 0x7E00_0000 == 0x3400_0000)
            || (w & 0x7E00_0000 == 0x3600_0000)
            || (w & 0x3A40_0000 == 0x2800_0000 && w >> 30 != 3)
            || (w & 0x3B20_0C00 == 0x3820_0800 && {
                let simd = (w >> 26) & 1 == 1;
                let size_bits = (w >> 30) & 3;
                let opc = (w >> 22) & 3;
                arm64_ldst_valid(size_bits, opc, simd) && if simd { opc & 1 == 0 } else { opc == 0 }
            });
        if !reads {
            return (None, true);
        }
    }
    let kills = (w & 0x7C00_0000 == 0x1400_0000)
        || (w & 0x3E40_0000 == 0x2840_0000 && w >> 30 != 3 && ((w >> 10) & 31) as u8 == rd)
        || (w & 0xFE00_0000 == 0xD600_0000
            && (w & 0xFFFF_FC1F == 0xD61F_0000
                || w & 0xFFFF_F81F == 0xD61F_081F
                || w & 0xFFFF_F800 == 0xD71F_0800
                || w & 0xFFFF_FC1F == 0xD63F_0000
                || w & 0xFFFF_F81F == 0xD63F_081F
                || w & 0xFFFF_F800 == 0xD73F_0800
                || w & 0xFFFF_FC1F == 0xD65F_0000
                || w == 0xD65F_0BFF
                || w == 0xD65F_0FFF));
    (None, kills)
}

fn find_in_slice(finder: &memchr::memmem::Finder<'_>, base: usize, data: &[u8], starts: usize, out: &mut Vec<usize>) {
    let mut offset = 0;
    while let Some(found) = finder.find(&data[offset..]) {
        let at = offset + found;
        if at >= starts {
            break;
        }
        out.push(base + at);
        offset = at + 1;
    }
}

fn arm64_kills_adrp_reg(word: u32, ins: Ins, rd: u8) -> bool {
    let reads = matches!(
        ins,
        Ins::Store { .. }
            | Ins::StorePair { .. }
            | Ins::StoreIndexed { .. }
            | Ins::BCond { .. }
            | Ins::Cbz { .. }
            | Ins::Tbz { .. }
    );
    (word & 31 == rd as u32 && !reads)
        || matches!(ins, Ins::LoadPair { rt2, simd: false, .. } if rt2 == rd)
        || matches!(ins, Ins::B(_) | Ins::Bl(_) | Ins::Br(_) | Ins::Blr(_) | Ins::Ret)
}

fn arm64_adrp_target(ins: Ins, rd: u8, page: usize) -> Option<usize> {
    match ins {
        Ins::Add {
            rn, imm, flags: false, ..
        } if rn == rd => Some(page.wrapping_add(imm as usize)),
        Ins::Load {
            rn,
            offset,
            mode: Addressing::Offset,
            ..
        }
        | Ins::Store {
            rn,
            offset,
            mode: Addressing::Offset,
            ..
        } if rn == rd && offset >= 0 => Some(page.wrapping_add(offset as usize)),
        _ => None,
    }
}

impl Image {
    pub fn new(base: usize, size: usize) -> Image {
        Image {
            base,
            size,
            mapped: vec![(0, size)],
            literals: vec![(0, size)],
            read_only_literals: Vec::new(),
            pointers: vec![(0, size)],
            read_only_pointers: Vec::new(),
            filter_host_literals: false,
            code: None,
            unwind: None,
            data_in_code: None,
            arm64: false,
            build: Err(Uncached::NotLoaded),
            index: Arc::default(),
        }
    }

    pub fn host() -> Option<Image> {
        let (base, size) = sys::host_image()?;
        let image = Image::loaded(base, size);
        Some(Image {
            filter_host_literals: true,
            ..image
        })
    }

    // `base` must start a loaded module whose headers are mapped.
    pub fn loaded(base: usize, size: usize) -> Image {
        let whole = Image::new(base, size);
        let int = |offset: usize, len: usize| whole.read_uint(base.checked_add(offset)?, len);
        let elf = whole.read(base, 4) == Some(&b"\x7fELF"[..]);
        let mut mapped = vec![(0, size)];
        let mut sections = Vec::new();
        let mut read_only_literals = Vec::new();
        let mut pointer_sections = Vec::new();
        let mut read_only_pointers = Vec::new();
        let mut code = None;
        let mut unwind = None;
        let mut data_in_code = None;
        let mut arm64 = false;
        let mut build = Err(Uncached::UnknownFormat);
        if let Some(pe) = int(0x3c, 4).filter(|&pe| whole.read(base + pe, 4) == Some(&b"PE\0\0"[..])) {
            code = int(pe + 0x2c, 4)
                .zip(int(pe + 0x1c, 4))
                .map(|(start, len)| (start, start + len))
                .filter(|&(_, end)| end <= size);
            unwind = int(pe + 0xa0, 4).zip(int(pe + 0xa4, 4));
            const MACHINE_ARM64: usize = 0xaa64;
            arm64 = int(pe + 4, 2) == Some(MACHINE_ARM64);
            const MACHINE_AMD64: usize = 0x8664;
            build = match int(pe + 4, 2) {
                Some(MACHINE_AMD64 | MACHINE_ARM64) => int(pe + 8, 4)
                    .zip(int(pe + 0x50, 4))
                    .zip(int(pe + 0x58, 4))
                    .map(|((stamp, size), checksum)| Build {
                        stamp: stamp as u32,
                        size: size as u32,
                        checksum: checksum as u32,
                    })
                    .ok_or(Uncached::PeHeaderUnreadable),
                Some(machine) => Err(Uncached::PeMachine(machine)),
                None => Err(Uncached::PeHeaderUnreadable),
            };
            const MEM_EXECUTE: usize = 0x2000_0000;
            const MEM_WRITE: usize = 0x8000_0000;
            const NEVER_LITERALS: [&[u8; 8]; 4] = [b".pdata\0\0", b".xdata\0\0", b".reloc\0\0", b".rsrc\0\0\0"];
            let table = pe + 0x18 + int(pe + 0x14, 2).unwrap_or(0);
            for header in (0..int(pe + 6, 2).unwrap_or(0)).map(|i| table + i * 40) {
                let (Some(name), Some(len), Some(start), Some(flags)) = (
                    whole.read(base + header, 8),
                    int(header + 8, 4),
                    int(header + 12, 4),
                    int(header + 36, 4),
                ) else {
                    break;
                };
                let end = start.saturating_add(len).min(size);
                if flags & MEM_EXECUTE == 0 && start < end && !NEVER_LITERALS.iter().any(|skip| name == &skip[..]) {
                    sections.push((start, end));
                    if flags & MEM_WRITE == 0 && name == b".rdata\0\0" {
                        read_only_literals.push((start, end));
                    }
                }
            }
            pointer_sections.clone_from(&sections);
            read_only_pointers.clone_from(&read_only_literals);
        } else if elf {
            const PT_LOAD: usize = 1;
            const PT_GNU_EH_FRAME: usize = 0x6474e550;
            const PT_GNU_RELRO: usize = 0x6474e552;
            const PF_X: usize = 1;
            const PF_W: usize = 2;
            mapped.clear();
            arm64 = int(0x12, 2) == Some(0xb7);
            let (phoff, phentsize, phnum) = (
                int(0x20, 8).unwrap_or(0),
                int(0x36, 2).unwrap_or(0),
                int(0x38, 2).unwrap_or(0),
            );
            let mut non_exec = Vec::new();
            let mut relro = None;
            for i in 0..phnum {
                let Some(header) = i.checked_mul(phentsize).and_then(|off| phoff.checked_add(off)) else {
                    break;
                };
                let (Some(kind), Some(flags), Some(vaddr), Some(memsz)) = (
                    int(header, 4),
                    header.checked_add(4).and_then(|o| int(o, 4)),
                    header.checked_add(0x10).and_then(|o| int(o, 8)),
                    header.checked_add(0x28).and_then(|o| int(o, 8)),
                ) else {
                    continue;
                };
                if kind == PT_GNU_EH_FRAME {
                    unwind = Some((vaddr, memsz));
                }
                if kind == PT_GNU_RELRO
                    && let Some(end) = vaddr.checked_add(memsz).map(|v| v.min(size))
                    && vaddr < end
                {
                    relro = Some((vaddr, end));
                }
                if kind != PT_LOAD {
                    continue;
                }
                let start = vaddr & !0xfff;
                let Some(end) = vaddr
                    .checked_add(memsz)
                    .and_then(|v| v.checked_add(0xfff))
                    .map(|v| (v & !0xfff).min(size))
                else {
                    continue;
                };
                if start < end {
                    match mapped.last_mut() {
                        Some((_, last)) if *last >= start => *last = end.max(*last),
                        _ => mapped.push((start, end)),
                    }
                    if flags & PF_X == 0 {
                        non_exec.push((start, end, flags & PF_W == 0));
                    }
                }
                if flags & PF_X != 0
                    && code.is_none()
                    && let Some(code_end) = vaddr.checked_add(memsz).map(|v| v.min(size))
                    && vaddr < code_end
                {
                    code = Some((vaddr, code_end));
                }
            }
            for (start, end, readonly) in non_exec {
                if readonly {
                    sections.push((start, end));
                    read_only_literals.push((start, end));
                } else if let Some((r_start, r_end)) = relro
                    && r_start < end
                    && r_end > start
                {
                    let ro_start = start.max(r_start);
                    let ro_end = end.min(r_end);
                    if start < ro_start {
                        sections.push((start, ro_start));
                    }
                    if ro_start < ro_end {
                        sections.push((ro_start, ro_end));
                        read_only_literals.push((ro_start, ro_end));
                    }
                    if ro_end < end {
                        sections.push((ro_end, end));
                    }
                } else {
                    sections.push((start, end));
                }
            }
            pointer_sections.clone_from(&sections);
            read_only_pointers.clone_from(&read_only_literals);
        } else if int(0, 4) == Some(0xfeedfacf) {
            const LC_SEGMENT_64: usize = 0x19;
            const LC_UUID: usize = 0x1b;
            const LC_FUNCTION_STARTS: usize = 0x26;
            const LC_DATA_IN_CODE: usize = 0x29;
            const VM_PROT_WRITE: usize = 0x2;
            const SG_READ_ONLY: usize = 0x10;
            const S_ZEROFILL: usize = 0x1;
            const S_GB_ZEROFILL: usize = 0xc;
            const S_THREAD_LOCAL_ZEROFILL: usize = 0x12;
            const S_ATTR_PURE_INSTRUCTIONS: usize = 0x8000_0000;
            const S_ATTR_SOME_INSTRUCTIONS: usize = 0x0000_0400;
            const NEVER_LITERALS: [&[u8; 16]; 12] = [
                b"__text\0\0\0\0\0\0\0\0\0\0",
                b"__text_startup\0\0",
                b"__stubs\0\0\0\0\0\0\0\0\0",
                b"__objc_stubs\0\0\0\0",
                b"__stub_helper\0\0\0",
                b"__init_offsets\0\0",
                b"__gcc_except_tab",
                b"__unwind_info\0\0\0",
                b"__eh_frame\0\0\0\0\0\0",
                b"__bss\0\0\0\0\0\0\0\0\0\0\0",
                b"__common\0\0\0\0\0\0\0\0",
                b"__thread_bss\0\0\0\0",
            ];
            mapped.clear();
            arm64 = int(4, 4) == Some(0x0100000c);
            build = Err(Uncached::NoMachoUuid);
            let ncmds = int(0x10, 4).unwrap_or(0);
            let sizeofcmds = int(0x14, 4).unwrap_or(0);
            let cmds_end = 0x20usize.checked_add(sizeofcmds).map(|e| e.min(size)).unwrap_or(0x20);
            let (mut text, mut files, mut starts, mut header) = (None, Vec::new(), None, 0x20usize);
            for _ in 0..ncmds {
                if cmds_end.saturating_sub(header) < 8 {
                    break;
                }
                let (Some(kind), Some(len)) = (int(header, 4), int(header + 4, 4)) else {
                    break;
                };
                let Some(next_header) = header.checked_add(len) else {
                    break;
                };
                if len < 8 || next_header > cmds_end {
                    break;
                }
                if kind == LC_UUID && len >= 24 {
                    build = base
                        .checked_add(header + 8)
                        .and_then(|a| whole.read(a, 16))
                        .map(Build::folded)
                        .ok_or(Uncached::NoMachoUuid);
                }
                if kind == LC_DATA_IN_CODE && len >= 16 && !arm64 {
                    data_in_code = int(header + 8, 4).zip(int(header + 12, 4));
                }
                if kind == LC_FUNCTION_STARTS && len >= 16 {
                    starts = int(header + 8, 4).zip(int(header + 12, 4));
                }
                if kind == LC_SEGMENT_64
                    && len >= 0x48
                    && let Some(segname) = base.checked_add(header + 8).and_then(|a| whole.read(a, 16))
                    && segname != b"__PAGEZERO\0\0\0\0\0\0"
                {
                    let (
                        Some(vaddr),
                        Some(memsz),
                        Some(offset),
                        Some(filesz),
                        Some(initprot),
                        Some(nsects),
                        Some(seg_flags),
                    ) = (
                        int(header + 0x18, 8),
                        int(header + 0x20, 8),
                        int(header + 0x28, 8),
                        int(header + 0x30, 8),
                        int(header + 0x3c, 4),
                        int(header + 0x40, 4),
                        int(header + 0x44, 4),
                    )
                    else {
                        break;
                    };
                    let text_base = *text.get_or_insert(vaddr);
                    let Some(rva) = vaddr.checked_sub(text_base) else {
                        break;
                    };
                    let Some(end) = rva.checked_add(memsz).map(|v| v.min(size)) else {
                        break;
                    };
                    if rva < end {
                        match mapped.last_mut() {
                            Some((_, last)) if *last >= rva => *last = end.max(*last),
                            _ => mapped.push((rva, end)),
                        }
                    }
                    files.push((offset, filesz, rva));
                    let is_linkedit = segname == b"__LINKEDIT\0\0\0\0\0\0";
                    let is_text_seg = segname == b"__TEXT\0\0\0\0\0\0\0\0\0\0";
                    let seg_readonly = (initprot & VM_PROT_WRITE) == 0 || (seg_flags & SG_READ_ONLY) != 0;
                    for i in 0..nsects {
                        let Some(section) = i
                            .checked_mul(0x50)
                            .and_then(|off| header.checked_add(0x48)?.checked_add(off))
                        else {
                            break;
                        };
                        if section.checked_add(0x50).is_none_or(|sec_end| sec_end > next_header) {
                            break;
                        }
                        let Some(sectname) = base.checked_add(section).and_then(|a| whole.read(a, 16)) else {
                            continue;
                        };
                        let Some((at, slen)) = int(section + 0x20, 8).zip(int(section + 0x28, 8)) else {
                            continue;
                        };
                        let Some(sec_start) = at.checked_sub(text_base) else {
                            continue;
                        };
                        let Some(sec_end) = sec_start.checked_add(slen).map(|e| e.min(size)) else {
                            continue;
                        };
                        if sec_start >= sec_end {
                            continue;
                        }
                        if rva == 0 && sectname == b"__text\0\0\0\0\0\0\0\0\0\0" {
                            code = Some((sec_start, sec_end));
                            continue;
                        }
                        if is_linkedit {
                            continue;
                        }
                        let sflags = int(section + 0x40, 4).unwrap_or(0);
                        let stype = sflags & 0xff;
                        if (sflags & (S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS)) != 0
                            || matches!(stype, S_ZEROFILL | S_GB_ZEROFILL | S_THREAD_LOCAL_ZEROFILL)
                            || NEVER_LITERALS.iter().any(|skip| sectname == &skip[..])
                        {
                            continue;
                        }
                        sections.push((sec_start, sec_end));
                        if seg_readonly {
                            read_only_literals.push((sec_start, sec_end));
                        }
                        if !is_text_seg {
                            pointer_sections.push((sec_start, sec_end));
                            if seg_readonly {
                                read_only_pointers.push((sec_start, sec_end));
                            }
                        }
                    }
                }
                header = next_header;
            }
            let mapped_file = |(at, len)| {
                files
                    .iter()
                    .find(|&&(offset, filesz, _)| {
                        offset
                            .checked_add(filesz)
                            .is_some_and(|end| (offset..end).contains(&at))
                    })
                    .and_then(|&(offset, _, rva)| Some((rva.checked_add(at.checked_sub(offset)?)?, len)))
            };
            unwind = starts.and_then(mapped_file);
            data_in_code = data_in_code.and_then(mapped_file);
        }
        let mut literals = if sections.is_empty() {
            let (from, to) = code.unwrap_or((0, 0));
            mapped
                .iter()
                .flat_map(|&(start, end)| [(start, end.min(from)), (start.max(to), end)])
                .filter(|&(start, end)| start < end)
                .collect()
        } else {
            sections
        };
        let mut pointers = if pointer_sections.is_empty() {
            literals.clone()
        } else {
            pointer_sections
        };
        literals.sort_unstable();
        read_only_literals.sort_unstable();
        pointers.sort_unstable();
        read_only_pointers.sort_unstable();
        let mut indexes = INDEXES.lock().unwrap_or_else(PoisonError::into_inner);
        indexes.retain(|(_, _, index)| index.strong_count() > 0);
        let index = match indexes.iter().find(|&&(at, len, _)| (at, len) == (base, size)) {
            Some((_, _, index)) => index.upgrade().unwrap_or_default(),
            None => {
                let index = Arc::<Index>::default();
                indexes.push((base, size, Arc::downgrade(&index)));
                index
            }
        };
        let mut image = Image {
            base,
            size,
            mapped,
            literals,
            read_only_literals,
            pointers,
            read_only_pointers,
            filter_host_literals: false,
            code,
            unwind,
            data_in_code,
            arm64,
            build,
            index,
        };
        if elf {
            image.build = image.elf_build_id().map(Build::folded).map_err(Uncached::Elf);
        }
        if image.build.is_err() {
            image.read_only_literals.clear();
            image.read_only_pointers.clear();
        }
        image
    }

    /// Drop cached scan tables to reclaim megabytes of RAM after startup.
    /// The compact locate-answer cache remains intact so `snapshot()` can still persist answers.
    pub fn release_tables(&self) {
        *self.index.calls.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.index.loads.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.index.indirect.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.index.functions.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self
            .index
            .location_columns
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        *self.index.pointer_slots.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.index.literal_filter.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn slices<'a>(&'a self, ranges: &'a [(usize, usize)]) -> impl Iterator<Item = (usize, &'a [u8])> {
        // SAFETY: each recorded range of a loaded module is mapped.
        ranges.iter().map(|&(start, end)| {
            (self.base + start, unsafe {
                std::slice::from_raw_parts((self.base + start) as *const u8, end - start)
            })
        })
    }

    fn segments(&self) -> impl Iterator<Item = (usize, &[u8])> {
        self.slices(&self.mapped)
    }

    pub fn read_uint(&self, addr: usize, len: usize) -> Option<usize> {
        little_endian(self.read(addr, len)?, 0, len)
    }

    pub fn read(&self, addr: usize, len: usize) -> Option<&[u8]> {
        let end = addr.checked_add(len)?;
        self.segments()
            .find(|&(start, bytes)| start <= addr && end <= start + bytes.len())
            .map(|(start, bytes)| &bytes[addr - start..end - start])
    }

    pub fn build(&self) -> Result<String, Uncached> {
        self.build.map(|build| {
            format!(
                "{SEARCH_RULES:08x}-{:08x}-{:08x}-{:08x}",
                build.stamp, build.size, build.checksum
            )
        })
    }

    pub fn elf_build_id(&self) -> Result<&[u8], BuildIdError> {
        const PT_NOTE: usize = 4;
        const NT_GNU_BUILD_ID: usize = 3;
        const PROGRAM_HEADER: usize = 0x38;
        let read = |offset: usize, len: usize| {
            self.base
                .checked_add(offset)
                .and_then(|at| self.read(at, len))
                .ok_or(BuildIdError::Unreadable)
        };
        let header = read(0, 0x40)?;
        let field = |offset, len| little_endian(header, offset, len).ok_or(BuildIdError::Unreadable);
        let (phoff, phentsize, phnum) = (field(0x20, 8)?, field(0x36, 2)?, field(0x38, 2)?);
        if phentsize < PROGRAM_HEADER {
            return Err(BuildIdError::BadProgramHeaders { entry_size: phentsize });
        }
        for entry in read(phoff, phentsize * phnum)?.chunks_exact(phentsize) {
            let field = |offset, len| little_endian(entry, offset, len).ok_or(BuildIdError::Unreadable);
            if field(0, 4)? != PT_NOTE {
                continue;
            }
            let notes = read(field(0x10, 8)?, field(0x20, 8)?)?;
            let mut cursor = 0;
            while let (Some(name_size), Some(desc_size), Some(kind)) = (
                little_endian(notes, cursor, 4),
                little_endian(notes, cursor + 4, 4),
                little_endian(notes, cursor + 8, 4),
            ) {
                let name_at = cursor + 12;
                let desc_at = name_at + name_size.next_multiple_of(4);
                let desc = desc_at
                    .checked_add(desc_size)
                    .and_then(|end| notes.get(desc_at..end))
                    .ok_or(BuildIdError::Unreadable)?;
                if kind == NT_GNU_BUILD_ID && notes.get(name_at..name_at + name_size) == Some(&b"GNU\0"[..]) {
                    return match desc {
                        [] => Err(BuildIdError::EmptyBuildId),
                        _ => Ok(desc),
                    };
                }
                cursor = desc_at + desc_size.next_multiple_of(4);
            }
        }
        Err(BuildIdError::NoBuildId)
    }

    pub fn restore(&self, saved: &[u8]) -> Result<usize, MalformedAnswers> {
        fn take<'a>(rest: &mut &'a [u8], len: usize) -> Result<&'a [u8], MalformedAnswers> {
            let (taken, after) = rest.split_at_checked(len).ok_or(MalformedAnswers)?;
            *rest = after;
            Ok(taken)
        }
        fn int(rest: &mut &[u8]) -> Result<u32, MalformedAnswers> {
            take(rest, 4).map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        fn int64(rest: &mut &[u8]) -> Result<u64, MalformedAnswers> {
            take(rest, 8).map(|bytes| u64::from_le_bytes(bytes.try_into().unwrap_or([0; 8])))
        }
        fn bytes(rest: &mut &[u8]) -> Result<Vec<u8>, MalformedAnswers> {
            let len = int(rest)? as usize;
            if len > ANSWER_NEEDLE_MAX {
                return Err(MalformedAnswers);
            }
            take(rest, len).map(<[u8]>::to_vec)
        }
        let mut rest = saved.strip_prefix(ANSWERS_MAGIC).ok_or(MalformedAnswers)?;
        let mut known = FastMap::with_capacity_and_hasher((rest.len() / 24).min(ANSWERS_MAX), Default::default());
        let mut resolved = FastMap::default();
        let expected_fp = loader_fingerprint();
        while !rest.is_empty() {
            let tag = take(&mut rest, 1)?[0];
            if tag == 16 {
                let record = rest;
                let raw_key = bytes(&mut rest)?;
                let key = String::from_utf8(raw_key).map_err(|_| MalformedAnswers)?;
                if key.is_empty() || known.len() + resolved.len() >= ANSWERS_MAX {
                    return Err(MalformedAnswers);
                }
                let proof_count = int(&mut rest)? as usize;
                if proof_count == 0 || proof_count > RESOLVED_PROOFS_MAX {
                    return Err(MalformedAnswers);
                }
                let mut proofs = Vec::with_capacity(proof_count);
                for _ in 0..proof_count {
                    let kind = take(&mut rest, 1)?[0];
                    let rva = int(&mut rest)?;
                    let proof = match kind {
                        0 | 1 => {
                            let len = take(&mut rest, 1)?[0];
                            if !(4..=16).contains(&len) {
                                return Err(MalformedAnswers);
                            }
                            let slice = take(&mut rest, len as usize)?;
                            let mut buf = [0u8; 16];
                            buf[..len as usize].copy_from_slice(slice);
                            ResolvedProof::Bytes {
                                in_code: kind == 1,
                                rva,
                                len,
                                bytes: buf,
                            }
                        }
                        2 => ResolvedProof::Pointer {
                            rva,
                            target_rva: int(&mut rest)?,
                        },
                        _ => return Err(MalformedAnswers),
                    };
                    proofs.push(proof);
                }
                let payload = match take(&mut rest, 1)?[0] {
                    0 => {
                        let word_count = int(&mut rest)? as usize;
                        if word_count > RESOLVED_WORDS_MAX {
                            return Err(MalformedAnswers);
                        }
                        let words: Vec<u64> = take(&mut rest, word_count * 8)?
                            .as_chunks::<8>()
                            .0
                            .iter()
                            .map(|&word| u64::from_le_bytes(word))
                            .collect();
                        let bytes = bytes(&mut rest)?;
                        ResolvedPayload::Ok { words, bytes }
                    }
                    1 => {
                        let msg = String::from_utf8(bytes(&mut rest)?).map_err(|_| MalformedAnswers)?;
                        ResolvedPayload::Err(msg)
                    }
                    _ => return Err(MalformedAnswers),
                };
                let checksum = XxHash64::oneshot(expected_fp, &record[..record.len() - rest.len()]);
                if int64(&mut rest)? == checksum
                    && resolved
                        .insert(
                            key,
                            ResolvedEntry {
                                proofs,
                                payload,
                                used: false,
                                saved: true,
                            },
                        )
                        .is_some()
                {
                    return Err(MalformedAnswers);
                }
                continue;
            }
            let query = match tag {
                0 => Query::Find(bytes(&mut rest)?),
                1 => Query::Lea(int(&mut rest)?),
                2 => Query::Call(int(&mut rest)?),
                3 => Query::Pointed(int(&mut rest)?, bytes(&mut rest)?),
                4 => Query::Code(bytes(&mut rest)?),
                5 => Query::Column(int(&mut rest)?, bytes(&mut rest)?),
                6 => Query::Indirect(int(&mut rest)?),
                7 => Query::CallsOver(int(&mut rest)?, int(&mut rest)?),
                8 => Query::CallersOver(int(&mut rest)?, int(&mut rest)?),
                9 => Query::File(bytes(&mut rest)?),
                10 => Query::LiteralSlice(bytes(&mut rest)?),
                11 => Query::ByteStore(int(&mut rest)?),
                12 => Query::PointerSlot(int(&mut rest)?),
                13 => Query::RelativeSlot(int(&mut rest)?),
                14 => Query::Arm64Word(int(&mut rest)?, int(&mut rest)?),
                15 => Query::Arm64WordPair(int(&mut rest)?, int(&mut rest)?, int(&mut rest)?),
                _ => return Err(MalformedAnswers),
            };
            let count = int(&mut rest)? as usize;
            if count > ANSWER_HITS_MAX || known.len() + resolved.len() >= ANSWERS_MAX {
                return Err(MalformedAnswers);
            }
            let hits: Vec<u32> = take(&mut rest, count * 4)?
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&hit| u32::from_le_bytes(hit))
                .collect();
            if !hits.is_sorted_by(|a, b| a < b)
                || known
                    .insert(
                        query,
                        Answer {
                            hits,
                            used: false,
                            saved: true,
                        },
                    )
                    .is_some()
            {
                return Err(MalformedAnswers);
            }
        }
        let restored = known.len() + resolved.len();
        let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers.known = known;
        answers.resolved = resolved;
        answers.changed = false;
        Ok(restored)
    }

    pub fn snapshot(&self) -> Option<Vec<u8>> {
        let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::mem::take(&mut answers.changed) {
            return None;
        }
        let mut saved = ANSWERS_MAGIC.to_vec();
        let put = |saved: &mut Vec<u8>, bytes: &[u8]| {
            saved.extend((bytes.len() as u32).to_le_bytes());
            saved.extend(bytes);
        };
        let mut known_used: Vec<(&Query, &Answer)> = answers.known.iter().filter(|(_, answer)| answer.used).collect();
        known_used.sort_unstable_by_key(|&(q, _)| q);
        for (query, answer) in known_used {
            match query {
                Query::Find(needle) => {
                    saved.push(0);
                    put(&mut saved, needle);
                }
                Query::Lea(target) => {
                    saved.push(1);
                    saved.extend(target.to_le_bytes());
                }
                Query::Call(target) => {
                    saved.push(2);
                    saved.extend(target.to_le_bytes());
                }
                Query::Pointed(target, rest) => {
                    saved.push(3);
                    saved.extend(target.to_le_bytes());
                    put(&mut saved, rest);
                }
                Query::Code(needle) => {
                    saved.push(4);
                    put(&mut saved, needle);
                }
                Query::Column(col, file) => {
                    saved.push(5);
                    saved.extend(col.to_le_bytes());
                    put(&mut saved, file);
                }
                Query::Indirect(slot) => {
                    saved.push(6);
                    saved.extend(slot.to_le_bytes());
                }
                Query::CallsOver(target, limit) => {
                    saved.push(7);
                    saved.extend(target.to_le_bytes());
                    saved.extend(limit.to_le_bytes());
                }
                Query::CallersOver(target, limit) => {
                    saved.push(8);
                    saved.extend(target.to_le_bytes());
                    saved.extend(limit.to_le_bytes());
                }
                Query::File(file) => {
                    saved.push(9);
                    put(&mut saved, file);
                }
                Query::LiteralSlice(text) => {
                    saved.push(10);
                    put(&mut saved, text);
                }
                Query::ByteStore(displacement) => {
                    saved.push(11);
                    saved.extend(displacement.to_le_bytes());
                }
                Query::PointerSlot(target) => {
                    saved.push(12);
                    saved.extend(target.to_le_bytes());
                }
                Query::RelativeSlot(target) => {
                    saved.push(13);
                    saved.extend(target.to_le_bytes());
                }
                Query::Arm64Word(mask, value) => {
                    saved.push(14);
                    saved.extend(mask.to_le_bytes());
                    saved.extend(value.to_le_bytes());
                }
                Query::Arm64WordPair(first, second, max_delta) => {
                    saved.push(15);
                    saved.extend(first.to_le_bytes());
                    saved.extend(second.to_le_bytes());
                    saved.extend(max_delta.to_le_bytes());
                }
            }
            saved.extend((answer.hits.len() as u32).to_le_bytes());
            saved.extend(answer.hits.iter().flat_map(|hit| hit.to_le_bytes()));
        }
        let fingerprint = loader_fingerprint();
        let mut resolved_used: Vec<(&String, &ResolvedEntry)> =
            answers.resolved.iter().filter(|(_, entry)| entry.used).collect();
        resolved_used.sort_unstable_by_key(|&(k, _)| k);
        for (key, entry) in resolved_used {
            saved.push(16);
            let start = saved.len();
            put(&mut saved, key.as_bytes());
            saved.extend((entry.proofs.len() as u32).to_le_bytes());
            for proof in &entry.proofs {
                match proof {
                    ResolvedProof::Bytes {
                        in_code,
                        rva,
                        len,
                        bytes,
                    } => {
                        saved.push(u8::from(*in_code));
                        saved.extend(rva.to_le_bytes());
                        saved.push(*len);
                        saved.extend(&bytes[..*len as usize]);
                    }
                    ResolvedProof::Pointer { rva, target_rva } => {
                        saved.push(2);
                        saved.extend(rva.to_le_bytes());
                        saved.extend(target_rva.to_le_bytes());
                    }
                }
            }
            match &entry.payload {
                ResolvedPayload::Ok { words, bytes } => {
                    saved.push(0);
                    saved.extend((words.len() as u32).to_le_bytes());
                    saved.extend(words.iter().flat_map(|word| word.to_le_bytes()));
                    put(&mut saved, bytes);
                }
                ResolvedPayload::Err(msg) => {
                    saved.push(1);
                    put(&mut saved, msg.as_bytes());
                }
            }
            saved.extend(XxHash64::oneshot(fingerprint, &saved[start..]).to_le_bytes());
        }
        for answer in answers.known.values_mut() {
            answer.saved = answer.used;
        }
        for entry in answers.resolved.values_mut() {
            entry.saved = entry.used;
        }
        Some(saved)
    }

    /// Revalidate the complete saved literal lookup without starting a scan on a cache miss.
    #[cfg(all(windows, target_arch = "x86_64"))]
    pub(crate) fn cached_literal_lea_refs(&self, saved: &[u8], needle: &[u8]) -> Option<Vec<usize>> {
        self.restore(saved).ok()?;
        let hits = (|| {
            let literals = self.recall(&Query::Find(needle.to_vec()))?;
            let mut sites = Vec::new();
            for literal in literals {
                sites.extend(self.recall(&Query::Lea((literal - self.base) as u32))?);
            }
            Some(sites)
        })();
        // The media lookup owns this temporary image and performs an ordinary scan if these answers fail.
        *self.index.answers.lock().unwrap_or_else(PoisonError::into_inner) = Answers::default();
        hits
    }

    pub fn unsaved(&self) {
        self.index
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .changed = true;
    }

    fn holds(&self, query: &Query, at: usize) -> bool {
        let reaches = |next: usize, rel: &[u8], target: u32| {
            let rel = i32::from_le_bytes([rel[0], rel[1], rel[2], rel[3]]);
            next.wrapping_add(rel as usize) == self.base + target as usize
        };
        let within = |ranges: &[(usize, usize)], len: usize| {
            ranges
                .iter()
                .any(|&(start, end)| self.base + start <= at && at + len <= self.base + end)
        };
        let code = self.code.map_or([(0, 0)], |code| [code]);
        if !match query {
            Query::Find(needle) => within(&self.literals, needle.len()),
            Query::Pointed(_, rest) => within(&self.literals, 8 + rest.len()),
            Query::Code(needle) => within(&code, needle.len()),
            Query::ByteStore(_) | Query::Arm64Word(..) | Query::Arm64WordPair(..) => within(&code, 4),
            Query::Lea(_) => within(&code, if self.arm64 { 4 } else { 7 }),
            Query::Call(_) => within(&code, if self.arm64 { 4 } else { 5 }),
            Query::Column(..) | Query::File(_) => within(&self.literals, 24),
            Query::LiteralSlice(_) => within(&self.literals, 8),
            Query::Indirect(_) => within(&code, 6),
            Query::CallsOver(..) | Query::CallersOver(..) | Query::PointerSlot(_) | Query::RelativeSlot(_) => true,
        } {
            return false;
        }
        match query {
            Query::Find(needle) | Query::Code(needle) => self.read(at, needle.len()) == Some(&needle[..]),
            Query::ByteStore(displacement) => self.has_byte_store(at, *displacement),
            Query::Arm64Word(mask, value) => {
                self.arm64
                    && self
                        .read(at, 4)
                        .and_then(|bytes| bytes.first_chunk::<4>().copied())
                        .is_some_and(|word| u32::from_le_bytes(word) & *mask == *value)
            }
            Query::Arm64WordPair(first, second, max_delta) => {
                self.arm64
                    && self
                        .read(at, 4)
                        .and_then(|bytes| bytes.first_chunk::<4>().copied())
                        .is_some_and(|word| u32::from_le_bytes(word) == *first)
                    && (4..=*max_delta as usize).step_by(4).any(|off| {
                        within(&code, off + 4)
                            && self
                                .read(at + off, 4)
                                .and_then(|bytes| bytes.first_chunk::<4>().copied())
                                .is_some_and(|word| u32::from_le_bytes(word) == *second)
                    })
            }
            Query::Pointed(target, rest) => self.read(at, 8 + rest.len()).is_some_and(|bytes| {
                bytes[..8] == (self.base + *target as usize).to_le_bytes() && bytes[8..] == rest[..]
            }),
            Query::PointerSlot(target) => self.is_pointer_slot(at, self.base + *target as usize),
            Query::RelativeSlot(target) => self.is_relative_slot(at, self.base + *target as usize),
            Query::Lea(target) if self.arm64 => {
                let want = self.base + *target as usize;
                let word = |addr: usize| self.read(addr, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
                let Some(first) = word(at) else {
                    return false;
                };
                match arm64::decode(first, at) {
                    Ins::Adr { target: got, .. } => got == want,
                    Ins::Adrp { rd, page } => {
                        for j in 1..9 {
                            let pc = at + j * 4;
                            if !within(&code, j * 4 + 4) {
                                break;
                            }
                            let Some(w) = word(pc) else {
                                break;
                            };
                            let ins = arm64::decode(w, pc);
                            if arm64_adrp_target(ins, rd, page) == Some(want) {
                                return true;
                            }
                            if arm64_kills_adrp_reg(w, ins, rd) {
                                break;
                            }
                        }
                        false
                    }
                    _ => false,
                }
            }
            Query::Lea(target) => self.read(at, 7).is_some_and(|code| {
                matches!(code[0], 0x48 | 0x4C)
                    && code[1] == 0x8D
                    && code[2] & 0xC7 == 0x05
                    && reaches(at + 7, &code[3..], *target)
            }),
            Query::Call(target) if self.arm64 => {
                let want = self.base + *target as usize;
                self.read(at, 4)
                    .map(|b| arm64::decode(u32::from_le_bytes(b.try_into().unwrap()), at))
                    .is_some_and(|ins| matches!(ins, Ins::Bl(got) | Ins::B(got) if got == want))
            }
            Query::Call(target) => self
                .read(at, 5)
                .is_some_and(|code| matches!(code[0], 0xE8 | 0xE9) && reaches(at + 5, &code[1..], *target)),
            Query::Column(col, file) => self.is_location(at, file, Some(*col)),
            Query::File(file) => self.is_location(at, file, None),
            Query::LiteralSlice(text) => self.is_literal_slice(at, text),
            Query::Indirect(slot) => self.read(at, 6).is_some_and(|code| {
                code[0] == 0xFF && matches!(code[1], 0x15 | 0x25) && reaches(at + 6, &code[2..], *slot)
            }),
            Query::CallsOver(target, _) => self.holds(&Query::Call(*target), at),
            Query::CallersOver(target, _) => {
                self.holds(&Query::Call(*target), at)
                    || self
                        .slot_branch(at, Branch::Call)
                        .is_some_and(|slot| self.is_pointer_slot(slot, self.base + *target as usize))
            }
        }
    }

    fn inside(&self, (start, end): (usize, usize), at: usize, len: usize) -> bool {
        self.base + start <= at && at.saturating_add(len) <= self.base + end
    }

    fn is_pointer_slot(&self, slot: usize, target: usize) -> bool {
        slot.is_multiple_of(8)
            && self.literals.iter().any(|&literals| self.inside(literals, slot, 8))
            && !self.code.is_some_and(|code| self.inside(code, slot, 1))
            && self.read_uint(slot, 8) == Some(target)
    }

    fn is_relative_slot(&self, slot: usize, target: usize) -> bool {
        slot.is_multiple_of(4)
            && self.literals.iter().any(|&literals| self.inside(literals, slot, 4))
            && !self.code.is_some_and(|code| self.inside(code, slot, 1))
            && self
                .try_read_i32(slot)
                .is_some_and(|offset| slot.wrapping_add_signed(offset as isize) == target)
    }

    fn is_literal_slice(&self, slot: usize, text: &[u8]) -> bool {
        let Some(target) = self.read_uint(slot, 8) else {
            return false;
        };
        self.read_uint(slot + 8, 8) == Some(text.len())
            && self.is_pointer_slot(slot, target)
            && self
                .literals
                .iter()
                .any(|&range| self.inside(range, target, text.len()))
            && self.read(target, text.len()) == Some(text)
    }

    fn slot_branch(&self, site: usize, branch: Branch) -> Option<usize> {
        let code = self
            .read(site, 6)
            .filter(|_| !self.arm64 && self.code.is_some_and(|code| self.inside(code, site, 6)))?;
        let opcode_matches = match branch {
            Branch::Call => code[1] == 0x15,
            Branch::CallOrJump => matches!(code[1], 0x15 | 0x25),
        };
        (code[0] == 0xFF && opcode_matches)
            .then(|| (site + 6).wrapping_add(i32::from_le_bytes([code[2], code[3], code[4], code[5]]) as usize))
    }

    fn recall(&self, query: &Query) -> Option<Vec<usize>> {
        self.build.ok()?;
        let saved = {
            let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
            let answer = answers.known.get_mut(query)?;
            let left_out = !answer.used && !answer.saved;
            answer.used = true;
            let hits = answer.hits.clone();
            answers.changed |= left_out;
            hits
        };
        let hits: Vec<usize> = saved.iter().map(|&hit| self.base + hit as usize).collect();
        hits.iter().all(|&at| self.holds(query, at)).then_some(hits)
    }

    fn resolved_holds(&self, proofs: &[ResolvedProof]) -> bool {
        !proofs.is_empty()
            && proofs.iter().all(|proof| match *proof {
                ResolvedProof::Bytes {
                    in_code,
                    rva,
                    len,
                    bytes,
                } => {
                    let len = len as usize;
                    let Some(addr) = self.base.checked_add(rva as usize) else {
                        return false;
                    };
                    if in_code && !self.code.is_some_and(|code| self.inside(code, addr, len)) {
                        return false;
                    }
                    self.read(addr, len) == Some(&bytes[..len])
                }
                ResolvedProof::Pointer { rva, target_rva } => {
                    let Some(addr) = self.base.checked_add(rva as usize) else {
                        return false;
                    };
                    let Some(target) = self.base.checked_add(target_rva as usize) else {
                        return false;
                    };
                    (target_rva as usize) < self.size && self.read_uint(addr, 8) == Some(target)
                }
            })
    }

    fn code_entry_proof(&self) -> Option<ResolvedProof> {
        let (cs, ce) = self.code?;
        let rva = u32::try_from(cs).ok()?;
        let addr = self.base.checked_add(cs)?;
        let len = 16.min(ce.checked_sub(cs)?);
        if len < 4 {
            return None;
        }
        let live = self.read(addr, len)?;
        let mut bytes = [0u8; 16];
        bytes[..len].copy_from_slice(live);
        Some(ResolvedProof::Bytes {
            in_code: true,
            rva,
            len: len as u8,
            bytes,
        })
    }

    /// Cache a pure locator's resolved output under `key`, validated by live proofs in the image.
    /// Re-runs `locate` whenever any proved target byte or rebased pointer disagrees.
    pub fn cached_locate<T>(
        &self,
        key: &str,
        encode: impl Fn(&T, &mut ResolvedWriter<'_>),
        decode: impl Fn(&mut ResolvedReader<'_>) -> Option<T>,
        locate: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        if self.build.is_err() || key.is_empty() || key.len() > ANSWER_NEEDLE_MAX {
            return locate();
        }
        let cached = {
            let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = answers.resolved.get_mut(key) {
                let left_out = !entry.used && !entry.saved;
                entry.used = true;
                let cloned = entry.clone();
                answers.changed |= left_out;
                Some(cloned)
            } else {
                None
            }
        };
        if let Some(entry) = cached {
            if self.resolved_holds(&entry.proofs) {
                match entry.payload {
                    ResolvedPayload::Ok { words, bytes } => {
                        let mut reader = ResolvedReader {
                            image: self,
                            proofs: &entry.proofs,
                            words: &words,
                            bytes: &bytes,
                        };
                        if let Some(value) = decode(&mut reader)
                            && reader.is_finished()
                        {
                            return Ok(value);
                        }
                    }
                    ResolvedPayload::Err(msg) => return Err(msg),
                }
            }
            let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
            if answers.resolved.remove(key).is_some() {
                answers.changed = true;
            }
        }
        let result = locate();
        match &result {
            Ok(value) => {
                let mut writer = ResolvedWriter {
                    image: self,
                    proofs: Vec::new(),
                    words: Vec::new(),
                    bytes: Vec::new(),
                    valid: true,
                };
                encode(value, &mut writer);
                if writer.valid
                    && !writer.proofs.is_empty()
                    && writer.words.len() <= RESOLVED_WORDS_MAX
                    && writer.bytes.len() <= ANSWER_NEEDLE_MAX
                {
                    let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
                    if answers.known.len() + answers.resolved.len() < ANSWERS_MAX || answers.resolved.contains_key(key)
                    {
                        answers.resolved.insert(
                            key.to_owned(),
                            ResolvedEntry {
                                proofs: writer.proofs,
                                payload: ResolvedPayload::Ok {
                                    words: writer.words,
                                    bytes: writer.bytes,
                                },
                                used: true,
                                saved: false,
                            },
                        );
                        answers.changed = true;
                    }
                }
            }
            Err(msg) if msg.len() <= ANSWER_NEEDLE_MAX => {
                if let Some(proof) = self.code_entry_proof() {
                    let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
                    if answers.known.len() + answers.resolved.len() < ANSWERS_MAX || answers.resolved.contains_key(key)
                    {
                        answers.resolved.insert(
                            key.to_owned(),
                            ResolvedEntry {
                                proofs: vec![proof],
                                payload: ResolvedPayload::Err(msg.clone()),
                                used: true,
                                saved: false,
                            },
                        );
                        answers.changed = true;
                    }
                }
            }
            Err(_) => {}
        }
        result
    }

    fn remember(&self, query: Query, hits: &[usize]) {
        let needle = match &query {
            Query::Find(needle)
            | Query::Code(needle)
            | Query::Pointed(_, needle)
            | Query::Column(_, needle)
            | Query::File(needle)
            | Query::LiteralSlice(needle) => needle.len(),
            Query::Lea(_)
            | Query::Call(_)
            | Query::Indirect(_)
            | Query::CallsOver(..)
            | Query::CallersOver(..)
            | Query::PointerSlot(_)
            | Query::RelativeSlot(_)
            | Query::ByteStore(_)
            | Query::Arm64Word(..)
            | Query::Arm64WordPair(..) => 0,
        };
        if self.build.is_err()
            || hits.len() > ANSWER_HITS_MAX
            || needle > ANSWER_NEEDLE_MAX
            || !hits.is_sorted_by(|a, b| a < b)
        {
            return;
        }
        let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if answers.known.len() + answers.resolved.len() < ANSWERS_MAX || answers.known.contains_key(&query) {
            let hits = hits.iter().map(|&at| (at - self.base) as u32).collect();
            answers.known.insert(
                query,
                Answer {
                    hits,
                    used: true,
                    saved: false,
                },
            );
            answers.changed = true;
        }
    }

    fn forget(&self, query: &Query) {
        let mut answers = self.index.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if answers.known.remove(query).is_some() {
            answers.changed = true;
        }
    }

    fn answered(&self, query: Query, search: impl FnOnce() -> Vec<usize>) -> Vec<usize> {
        self.recall(&query).unwrap_or_else(|| {
            let hits = search();
            self.remember(query, &hits);
            hits
        })
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn find(&self, needle: &[u8]) -> Vec<usize> {
        if self.build.is_err() || needle.is_empty() {
            return self.search(needle);
        }
        let pointer = needle
            .first_chunk::<8>()
            .and_then(|pointer| usize::from_le_bytes(*pointer).checked_sub(self.base))
            .filter(|&target| target < self.size);
        let query = match pointer {
            Some(target) => Query::Pointed(target as u32, needle[8..].to_vec()),
            None => Query::Find(needle.to_vec()),
        };
        self.answered(query, || self.search(needle))
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn find_code(&self, needle: &[u8]) -> Option<Vec<usize>> {
        let code = self.code()?;
        Some(if self.build.is_err() || needle.is_empty() {
            code.search(needle)
        } else {
            self.answered(Query::Code(needle.to_vec()), || code.search(needle))
        })
    }

    /// Find byte-store sites at `displacement`, retaining only verified store instructions.
    /// On x86-64 returns the 4-byte displacement offset; on arm64 returns the instruction address.
    pub(crate) fn byte_store_offsets(&self, displacement: usize) -> Option<Vec<usize>> {
        let code = self.code()?;
        if self.arm64 {
            let Ok(displacement) = u32::try_from(displacement) else {
                return Some(Vec::new());
            };
            if displacement > 0xfff {
                return Some(Vec::new());
            }
            let search = || {
                let Some(bytes) = code.read(code.base, code.size) else {
                    return Vec::new();
                };
                let strb = 0x3900_0000u32 | (displacement << 10);
                let sturb = (displacement <= 255).then_some(0x3800_0000u32 | (displacement << 12));
                let mut out = Vec::new();
                scan_arm64_masked_words_2(code.base, bytes, 0xFFFF_FC00, strb, sturb, |at| out.push(at));
                out
            };
            return Some(if self.build.is_err() {
                search()
            } else {
                self.answered(Query::ByteStore(displacement), search)
            });
        }
        let operand = (displacement as u32).to_le_bytes();
        let Ok(displacement) = u32::try_from(displacement) else {
            return self.find_code(&operand);
        };
        Some(self.answered(Query::ByteStore(displacement), || {
            let mut sites = code.search(&operand);
            sites.retain(|&hit| self.has_byte_store(hit, displacement));
            sites
        }))
    }

    /// Find arm64 instructions in the code section where `word & mask == value & mask`.
    pub(crate) fn find_arm64_words(&self, mask: u32, value: u32) -> Option<Vec<usize>> {
        if !self.arm64 {
            return Some(Vec::new());
        }
        let code = self.code()?;
        let value = value & mask;
        let search = || {
            let Some(bytes) = code.read(code.base, code.size) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            scan_arm64_masked_words(code.base, bytes, mask, value, |at| out.push(at));
            out
        };
        Some(if self.build.is_err() {
            search()
        } else {
            self.answered(Query::Arm64Word(mask, value), search)
        })
    }

    /// Find arm64 instructions equal to `first` that are followed within `4..=max_delta` bytes by `second`.
    pub(crate) fn find_arm64_word_pair(&self, first: u32, second: u32, max_delta: u32) -> Option<Vec<usize>> {
        if !self.arm64 || max_delta < 4 {
            return Some(Vec::new());
        }
        let code = self.code()?;
        let search = || {
            let Some(bytes) = code.read(code.base, code.size) else {
                return Vec::new();
            };
            let words = bytes.as_chunks::<4>().0;
            let max_steps = (max_delta / 4) as usize;
            let mut out = Vec::new();
            scan_arm64_masked_words(code.base, bytes, u32::MAX, first, |at| {
                let idx = (at - code.base) / 4;
                let end = (idx + max_steps + 1).min(words.len());
                if words[idx + 1..end]
                    .iter()
                    .any(|chunk| u32::from_le_bytes(*chunk) == second)
                {
                    out.push(at);
                }
            });
            out
        };
        Some(if self.build.is_err() {
            search()
        } else {
            self.answered(Query::Arm64WordPair(first, second, max_delta), search)
        })
    }

    fn has_byte_store(&self, hit: usize, displacement: u32) -> bool {
        if self.arm64 {
            return self
                .read(hit, 4)
                .and_then(|bytes| bytes.first_chunk::<4>().copied())
                .is_some_and(|word| arm64_is_byte_store(u32::from_le_bytes(word), displacement));
        }
        [2, 3].into_iter().any(|len| {
            let store = hit.wrapping_sub(len);
            self.read(store, 0x30).is_some_and(|code| {
                let ins = Decoder::with_ip(64, code, store as u64, DecoderOptions::NONE).decode();
                byte_store_ends_at(&ins, hit, displacement as usize)
            })
        })
    }

    fn literal_keys(needle: &[u8]) -> Vec<usize> {
        let mut keys: Vec<_> = needle[..needle.len().min(LITERAL_PREFIX_BYTES)]
            .windows(3)
            .filter_map(LiteralFilter::gram)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    fn search(&self, needle: &[u8]) -> Vec<usize> {
        let mut out = Vec::new();
        if needle.is_empty() {
            return out;
        }
        let finder = memchr::memmem::Finder::new(needle);
        let keys = (self.filter_host_literals && !self.read_only_literals.is_empty())
            .then(|| Self::literal_keys(needle))
            .filter(|keys| !keys.is_empty());
        for (base, haystack) in self.slices(&self.literals) {
            if let Some(keys) = &keys
                && self.is_read_only_literal_slice(base, haystack)
                && self.search_filtered_literals(base, haystack, needle.len(), &finder, keys, &mut out)
            {
                continue;
            }
            find_in_slice(&finder, base, haystack, haystack.len(), &mut out);
        }
        out
    }

    fn search_filtered_literals(
        &self,
        base: usize,
        data: &[u8],
        needle_len: usize,
        finder: &memchr::memmem::Finder<'_>,
        keys: &[usize],
        out: &mut Vec<usize>,
    ) -> bool {
        let stored = self.index.literal_filter.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(filter) = stored.as_ref() {
            return filter.search(base, data, finder, needle_len, keys, out);
        }
        drop(stored);
        let _writes = LITERAL_WRITES.lock().unwrap_or_else(PoisonError::into_inner);
        self.index
            .literal_filter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(|| LiteralFilter::build(self.slices(&self.read_only_literals)))
            .search(base, data, finder, needle_len, keys, out)
    }

    // A false in `mask` makes that position a wildcard.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn find_masked(&self, needle: &[u8], mask: &[bool]) -> Vec<usize> {
        let mut out = Vec::new();
        if needle.is_empty() || needle.len() != mask.len() {
            return out;
        }
        let mut anchor = 0..0;
        let mut start = 0;
        for (end, &fixed) in mask.iter().chain(std::iter::once(&false)).enumerate() {
            if !fixed {
                if end - start > anchor.len() {
                    anchor = start..end;
                }
                start = end + 1;
            }
        }
        for (base, haystack) in self.segments() {
            if needle.len() > haystack.len() {
                continue;
            }
            let candidates = haystack.len() - needle.len() + 1;
            if anchor.is_empty() {
                out.extend((0..candidates).map(|offset| base + offset));
                continue;
            }

            let search = &haystack[anchor.start..candidates + anchor.end - 1];
            let finder = memchr::memmem::Finder::new(&needle[anchor.clone()]);
            let mut start = 0;
            while let Some(offset) = finder.find(&search[start..]) {
                let offset = start + offset;
                if needle
                    .iter()
                    .zip(mask)
                    .enumerate()
                    .all(|(i, (&byte, &fixed))| !fixed || haystack[offset + i] == byte)
                {
                    out.push(base + offset);
                }
                start = offset + 1;
            }
        }
        out
    }

    pub fn code(&self) -> Option<Self> {
        let (start, end) = self.code?;
        Some(Self {
            arm64: self.arm64,
            ..Self::new(self.base + start, end - start)
        })
    }

    fn scan(&self, kind: Reference, mut found: impl FnMut(usize, usize)) {
        let code = self.code();
        let image = code.as_ref().unwrap_or(self);
        for (base, h) in image.segments() {
            if self.arm64 {
                let calls = match kind {
                    Reference::Call => true,
                    Reference::Load => false,
                    Reference::Indirect => continue,
                };
                let word = |i: usize| u32::from_le_bytes(h[i * 4..i * 4 + 4].try_into().unwrap());
                for i in 0..h.len() / 4 {
                    let at = base + i * 4;
                    if word(i) & 0x7C00_0000 != 0x1400_0000 && word(i) & 0x1F00_0000 != 0x1000_0000 {
                        continue;
                    }
                    match arm64::decode(word(i), at) {
                        Ins::Bl(target) | Ins::B(target) if calls => found(at, target),
                        Ins::Adr { target, .. } if !calls => found(at, target),
                        Ins::Adrp { rd, page } if !calls => {
                            for j in i + 1..(i + 9).min(h.len() / 4) {
                                let w = word(j);
                                let ins = arm64::decode(w, base + j * 4);
                                if let Some(target) = arm64_adrp_target(ins, rd, page) {
                                    found(at, target);
                                }
                                if arm64_kills_adrp_reg(w, ins, rd) {
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            match kind {
                Reference::Call => {
                    let Some(opcodes) = h.get(..h.len().saturating_sub(4)) else {
                        continue;
                    };
                    for i in memchr::memchr2_iter(0xE8, 0xE9, opcodes) {
                        let rel = i32::from_le_bytes([h[i + 1], h[i + 2], h[i + 3], h[i + 4]]);
                        found(base + i, (base + i).wrapping_add(5).wrapping_add(rel as usize));
                    }
                }
                Reference::Load => {
                    let Some(opcodes) = h.get(1..h.len().saturating_sub(6)) else {
                        continue;
                    };
                    for i in memchr::memchr_iter(0x8D, opcodes) {
                        if (h[i] == 0x48 || h[i] == 0x4C) && h[i + 2] & 0xC7 == 0x05 {
                            let rel = i32::from_le_bytes([h[i + 3], h[i + 4], h[i + 5], h[i + 6]]);
                            found(base + i, (base + i).wrapping_add(7).wrapping_add(rel as usize));
                        }
                    }
                }
                Reference::Indirect => {
                    let Some(opcodes) = h.get(..h.len().saturating_sub(5)) else {
                        continue;
                    };
                    for i in memchr::memchr_iter(0xFF, opcodes) {
                        if matches!(h[i + 1], 0x15 | 0x25) {
                            let rel = i32::from_le_bytes([h[i + 2], h[i + 3], h[i + 4], h[i + 5]]);
                            found(base + i, (base + i).wrapping_add(6).wrapping_add(rel as usize));
                        }
                    }
                }
            }
        }
    }

    fn scan_calls_and_loads(&self, calls: &mut Vec<u64>, loads: &mut Vec<u64>) {
        #[inline]
        fn push_packed(out: &mut Vec<u64>, entry: u64) {
            // Gradual growth keeps the spare capacity of large Windows tables small.
            const GROWTH_CHUNK: usize = 32 * 1024;
            if cfg!(windows) && out.len() == out.capacity() && out.capacity() >= GROWTH_CHUNK {
                out.reserve_exact((out.capacity() / 4).max(GROWTH_CHUNK));
            }
            out.push(entry);
        }

        let code = self.code();
        let image = code.as_ref().unwrap_or(self);
        let macho_starts = self.arm64.then(|| self.macho_function_starts()).flatten();
        let code_end_rva = self.code.map_or(self.size, |(_, end)| end);
        for (base, h) in image.segments() {
            let base_rva = base - self.base;
            if self.arm64 {
                let words = h.as_chunks::<4>().0;
                let starts_slice: &[u32] = macho_starts.as_deref().map_or(&[], Vec::as_slice);
                let mut func_idx = 0usize;
                for (i, chunk) in words.iter().enumerate() {
                    let w = u32::from_le_bytes(*chunk);
                    if w & 0x7C00_0000 == 0x1400_0000 {
                        let site_rva = base_rva + i * 4;
                        let at = base + i * 4;
                        let imm = (((w as i32) << 6) >> 6) as isize * 4;
                        let to = at.wrapping_add(imm as usize);
                        if let Some(to_rva) = to.checked_sub(self.base).filter(|&r| r < self.size) {
                            // Skip intra-function unconditional `b` jumps into the interior of the same function.
                            if w >> 31 == 0 && !starts_slice.is_empty() {
                                while func_idx + 1 < starts_slice.len()
                                    && (starts_slice[func_idx + 1] as usize) <= site_rva
                                {
                                    func_idx += 1;
                                }
                                let f_start = starts_slice[func_idx] as usize;
                                let f_end = starts_slice
                                    .get(func_idx + 1)
                                    .map_or(code_end_rva, |&next| next as usize);
                                if site_rva >= f_start && to_rva > f_start && to_rva < f_end {
                                    continue;
                                }
                            }
                            push_packed(calls, (to_rva as u64) << 32 | site_rva as u64);
                        }
                    } else if w & 0x1F00_0000 == 0x1000_0000 {
                        let at = base + i * 4;
                        let site_rva = (base_rva + i * 4) as u64;
                        let raw = ((w >> 3) & 0x1F_FFFC) | ((w >> 29) & 3);
                        let imm = (((raw as i32) << 11) >> 11) as isize;
                        if w >> 31 == 0 {
                            let to = at.wrapping_add(imm as usize);
                            if let Some(to_rva) = to.checked_sub(self.base).filter(|&r| r < self.size) {
                                push_packed(loads, (to_rva as u64) << 32 | site_rva);
                            }
                        } else {
                            let rd = (w & 31) as u8;
                            let page = (at & !0xfff).wrapping_add((imm << 12) as usize);
                            let limit = (i + 9).min(words.len());
                            for next in &words[i + 1..limit] {
                                let (target, kills) = arm64_adrp_step(u32::from_le_bytes(*next), rd, page);
                                if let Some(to) = target
                                    && let Some(to_rva) = to.checked_sub(self.base).filter(|&r| r < self.size)
                                {
                                    push_packed(loads, (to_rva as u64) << 32 | site_rva);
                                }
                                if kills {
                                    break;
                                }
                            }
                        }
                    }
                }
                continue;
            }
            let Some(opcodes) = h.get(..h.len().saturating_sub(4)) else {
                continue;
            };
            for i in memchr::memchr3_iter(0xE8, 0xE9, 0x8D, opcodes) {
                match h[i] {
                    0xE8 | 0xE9 => {
                        let rel = i32::from_le_bytes([h[i + 1], h[i + 2], h[i + 3], h[i + 4]]);
                        let to = (base + i).wrapping_add(5).wrapping_add(rel as usize);
                        if let Some(to_rva) = to.checked_sub(self.base).filter(|&r| r < self.size) {
                            push_packed(calls, (to_rva as u64) << 32 | (base_rva + i) as u64);
                        }
                    }
                    0x8D if i >= 1 && i + 6 <= h.len() => {
                        let site = i - 1;
                        if (h[site] == 0x48 || h[site] == 0x4C) && h[i + 1] & 0xC7 == 0x05 {
                            let rel = i32::from_le_bytes([h[i + 2], h[i + 3], h[i + 4], h[i + 5]]);
                            let to = (base + site).wrapping_add(7).wrapping_add(rel as usize);
                            if let Some(to_rva) = to.checked_sub(self.base).filter(|&r| r < self.size) {
                                push_packed(loads, (to_rva as u64) << 32 | (base_rva + site) as u64);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn build_reference_table(&self, kind: Reference) -> Arc<Vec<u64>> {
        let slot = match kind {
            Reference::Load => &self.index.loads,
            Reference::Call => &self.index.calls,
            Reference::Indirect => &self.index.indirect,
        };
        if let Some(existing) = slot.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            return existing.clone();
        }
        if matches!(kind, Reference::Call | Reference::Load) {
            let code_len = self.code.map_or(0, |(start, end)| end.saturating_sub(start));
            let (mut calls, mut loads) = if cfg!(windows) {
                (Vec::new(), Vec::new())
            } else {
                (Vec::with_capacity(code_len / 20), Vec::with_capacity(code_len / 128))
            };
            self.scan_calls_and_loads(&mut calls, &mut loads);
            radix_sort_by_high32(&mut calls);
            calls.dedup();
            if cfg!(windows) {
                calls.shrink_to_fit();
            }
            radix_sort_by_high32(&mut loads);
            loads.dedup();
            if cfg!(windows) {
                loads.shrink_to_fit();
            }
            let calls_arc = Arc::new(calls);
            let loads_arc = Arc::new(loads);
            let saved_calls = self
                .index
                .calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(|| calls_arc.clone())
                .clone();
            let saved_loads = self
                .index
                .loads
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(|| loads_arc.clone())
                .clone();
            return match kind {
                Reference::Call => saved_calls,
                Reference::Load => saved_loads,
                Reference::Indirect => unreachable!(),
            };
        }
        let rva = |to: usize| to.checked_sub(self.base).filter(|&to| to < self.size);
        let mut built = Vec::new();
        self.scan(kind, |site, to| {
            if let Some(to) = rva(to) {
                const GROWTH_CHUNK: usize = 32 * 1024;
                if cfg!(windows) && built.len() == built.capacity() && built.capacity() >= GROWTH_CHUNK {
                    built.reserve_exact((built.capacity() / 4).max(GROWTH_CHUNK));
                }
                built.push((to as u64) << 32 | (site - self.base) as u64);
            }
        });
        radix_sort_by_high32(&mut built);
        built.dedup();
        built.shrink_to_fit();
        let arc = Arc::new(built);
        slot.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(|| arc.clone())
            .clone()
    }

    fn refs(&self, kind: Reference, target: usize) -> Vec<usize> {
        self.refs_where(kind, target, ReferenceLimit::All, |_| true)
    }

    fn refs_where(
        &self,
        kind: Reference,
        target: usize,
        limit: ReferenceLimit,
        keep: impl Fn(usize) -> bool,
    ) -> Vec<usize> {
        let max = match limit {
            ReferenceLimit::All => usize::MAX,
            ReferenceLimit::First(max) | ReferenceLimit::Proof(max) => max,
        };
        if self.code.is_none() {
            let mut out = Vec::new();
            self.scan(kind, |site, to| {
                if to == target && keep(site) {
                    out.push(site);
                }
            });
            out.truncate(max);
            return out;
        }
        let Some(rva) = target.checked_sub(self.base).filter(|&rva| rva < self.size) else {
            return Vec::new();
        };
        let query = match kind {
            Reference::Load => Query::Lea(rva as u32),
            Reference::Call => Query::Call(rva as u32),
            Reference::Indirect => Query::Indirect(rva as u32),
        };
        if let Some(hits) = self.recall(&query) {
            return hits.into_iter().filter(|&site| keep(site)).take(max).collect();
        }
        let table = self.build_reference_table(kind);
        let from = table.partition_point(|&entry| entry >> 32 < rva as u64);
        let to = table.partition_point(|&entry| entry >> 32 <= rva as u64);
        let entries = &table[from..to];
        let address = |&entry: &u64| self.base + entry as u32 as usize;
        if to - from > max {
            if matches!(limit, ReferenceLimit::Proof(_)) {
                // A threshold proof can use any qualifying sites. Concentrating the witnesses
                // keeps warm revalidation from touching as many code pages.
                let mut pages: Vec<_> = entries.chunk_by(|a, b| *a as u32 / 4096 == *b as u32 / 4096).collect();
                pages.sort_unstable_by_key(|page| (std::cmp::Reverse(page.len()), page[0]));
                let mut proof: Vec<_> = pages
                    .into_iter()
                    .flatten()
                    .map(address)
                    .filter(|&site| keep(site))
                    .take(max)
                    .collect();
                proof.sort_unstable();
                return proof;
            }
            return entries
                .iter()
                .map(address)
                .filter(|&site| keep(site))
                .take(max)
                .collect();
        }
        let all: Vec<usize> = entries.iter().map(address).collect();
        self.remember(query, &all);
        all.into_iter().filter(|&site| keep(site)).collect()
    }

    // Every `lea reg, [rip + disp]` whose effective address is `target`. On arm64 every `adr`, and
    // every `adrp` (the reported site) followed by an `add`/`ldr`/`str` on its register.
    pub fn lea_refs(&self, target: usize) -> Vec<usize> {
        self.refs(Reference::Load, target)
    }

    #[allow(dead_code)]
    pub fn call_refs(&self, target: usize) -> Vec<usize> {
        self.refs(Reference::Call, target)
    }

    pub fn calls_in(&self, start: usize, end: usize) -> Vec<(usize, usize)> {
        self.branches(start, end, Callees::DIRECT)
    }

    pub fn callees(&self, function: usize, rule: Callees) -> Vec<usize> {
        self.branches_of(function, rule)
            .into_iter()
            .map(|(_, target)| target)
            .collect()
    }

    pub fn branches_of(&self, function: usize, rule: Callees) -> Vec<(usize, usize)> {
        self.function_bounds(function)
            .map_or_else(Vec::new, |(start, end)| self.branches(start, end, rule))
    }

    pub fn branches(&self, start: usize, end: usize, rule: Callees) -> Vec<(usize, usize)> {
        let Some(bytes) = end.checked_sub(start).and_then(|len| self.read(start, len)) else {
            return Vec::new();
        };
        let found: Vec<(usize, usize)> = if self.arm64 {
            let mut found = Vec::new();
            for (i, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
                let w = u32::from_le_bytes(*chunk);
                if w & 0x7C00_0000 == 0x1400_0000 {
                    let site = start + i * 4;
                    let imm = (((w as i32) << 6) >> 6) as isize * 4;
                    let target = site.wrapping_add(imm as usize);
                    if w >> 31 == 1 {
                        found.push((site, target));
                    } else {
                        match rule.arm64.jumps {
                            Arm64Jumps::EndWalkOutside if !(start..end).contains(&target) => break,
                            Arm64Jumps::Counted => found.push((site, target)),
                            Arm64Jumps::Skipped | Arm64Jumps::EndWalkOutside => {}
                        }
                    }
                } else if rule.reach == Reach::FirstReturn
                    && (w & 0xFFFF_FC1F == 0xD65F_0000 || w == 0xD65F_0BFF || w == 0xD65F_0FFF)
                {
                    break;
                }
            }
            found
        } else {
            Decoder::with_ip(64, bytes, start as u64, DecoderOptions::NONE)
                .into_iter()
                .take_while(|ins| match rule.reach {
                    Reach::Body => true,
                    Reach::FirstReturn => ins.mnemonic() != Mnemonic::Ret,
                })
                .filter_map(|ins| Some((ins.ip() as usize, self.x86_branch_target(&ins, rule.x86)?)))
                .collect()
        };
        let mut out = Vec::with_capacity(found.len());
        let mut small_callees: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (site, target) in found {
            let follow = match rule.own {
                Own::Dropped(_) if (start..end).contains(&target) => continue,
                Own::Dropped(follow) => follow,
                Own::Kept => Follow::Nothing,
            };
            out.push((site, target));
            match rule.arm64.thunks {
                Arm64Thunks::Kept => {}
                Arm64Thunks::LookedThrough => out.extend(self.arm64_thunk_destination(target).map(|dest| (site, dest))),
            }
            match follow {
                Follow::Nothing => {}
                Follow::SmallCallees => {
                    let inner = small_callees
                        .entry(target)
                        .or_insert_with(|| match self.function_bounds(target) {
                            Some((from, to)) if to - from <= SMALL_CALLEE_MAX_BYTES => self.callees(
                                target,
                                Callees {
                                    own: Own::Dropped(Follow::Nothing),
                                    ..rule
                                },
                            ),
                            _ => Vec::new(),
                        });
                    out.extend(inner.iter().map(|&callee| (site, callee)));
                }
            }
        }
        out
    }

    fn x86_branch_target(&self, ins: &Instruction, rule: X86Rule) -> Option<usize> {
        let jump = match ins.mnemonic() {
            Mnemonic::Call => false,
            Mnemonic::Jmp => true,
            _ => return None,
        };
        let counted = !jump
            || match rule.jumps {
                X86Jumps::Skipped => false,
                X86Jumps::Rel32 => ins.code() == Code::Jmp_rel32_64,
                X86Jumps::Any => true,
            };
        counted.then(|| self.branch_target(ins, rule.slots)).flatten()
    }

    pub fn branch_target(&self, ins: &Instruction, slots: Slots) -> Option<usize> {
        match ins.op0_kind() {
            OpKind::NearBranch64 => Some(ins.near_branch_target() as usize),
            OpKind::Memory if ins.is_ip_rel_memory_operand() => self.slot(ins.ip_rel_memory_address() as usize, slots),
            _ => None,
        }
    }

    pub fn slot(&self, slot: usize, rule: Slots) -> Option<usize> {
        let raw = u64::from_le_bytes(self.read(slot, 8)?.try_into().ok()?);
        let target = raw as usize;
        match rule {
            Slots::Skipped => None,
            Slots::Unchecked => Some(target),
            Slots::InCode => {
                let (start, end) = self.code?;
                (self.base + start..self.base + end).contains(&target).then_some(target)
            }
            Slots::InImage if (self.base..self.base + self.size).contains(&target) => Some(target),
            Slots::InImage => {
                let rva = (raw & SLOT_RVA_MASK) as usize;
                (raw >> 63 == 0 && rva > 0 && rva < self.size).then_some(self.base + rva)
            }
        }
    }

    fn arm64_thunk_destination(&self, target: usize) -> Option<usize> {
        if !self.arm64 {
            return None;
        }
        let (from, to) = self
            .function_bounds(target)
            .filter(|&(from, to)| from == target && to - from <= ARM64_THUNK_MAX_BYTES)?;
        let words = self.read(from, to - from).unwrap_or_default().as_chunks::<4>().0;
        let code: Vec<Ins> = words
            .iter()
            .enumerate()
            .map(|(i, word)| arm64::decode(u32::from_le_bytes(*word), from + i * 4))
            .collect();
        let has_prologue = code.iter().any(|ins| {
            matches!(ins, Ins::Add { rd: 31, rn: 31, imm, flags: false } if *imm < 0)
                || matches!(
                    ins,
                    Ins::StorePair {
                        rn: 31,
                        mode: Addressing::PreIndex,
                        ..
                    }
                )
        });
        match code.last() {
            Some(&Ins::B(dest)) if !has_prologue && !(from..to).contains(&dest) => Some(dest),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn pointer_refs(&self, target: usize) -> Vec<usize> {
        if self.build.is_ok()
            && let Some(offset) = target.checked_sub(self.base).filter(|&offset| offset < self.size)
        {
            return self.answered(Query::PointerSlot(offset as u32), || self.search_pointer_slots(target));
        }
        self.find(&target.to_le_bytes())
            .into_iter()
            .filter(|&at| self.is_pointer_slot(at, target))
            .collect()
    }

    fn search_pointer_slots(&self, target: usize) -> Vec<usize> {
        let mut hits = Vec::new();
        let needle = target.to_le_bytes();
        if !self.read_only_pointers.is_empty()
            && let Some(offset) = target.checked_sub(self.base).filter(|&o| o < self.size)
        {
            let slots = self.pointer_slots();
            let offset = offset as u64;
            let first = slots.partition_point(|&entry| entry >> 32 < offset);
            let end = slots.partition_point(|&entry| entry >> 32 <= offset);
            hits.extend(slots[first..end].iter().map(|&entry| self.base + entry as u32 as usize));
        }
        for (base, haystack) in self.slices(&self.pointers) {
            if self.is_read_only_pointer_slice(base, haystack) {
                continue;
            }
            let align = base.next_multiple_of(8) - base;
            let (words, _) = haystack.get(align..).unwrap_or_default().as_chunks::<8>();
            hits.extend(
                words
                    .iter()
                    .enumerate()
                    .filter_map(|(i, word)| (*word == needle).then_some(base + align + i * 8)),
            );
        }
        hits.retain(|&at| self.is_pointer_slot(at, target));
        hits.sort_unstable();
        hits.dedup();
        hits
    }

    fn pointer_slots(&self) -> Arc<Vec<u64>> {
        let mut slots = self.index.pointer_slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots
            .get_or_insert_with(|| {
                let mut entries = Vec::new();
                for (base, haystack) in self.slices(&self.read_only_pointers) {
                    let align = base.next_multiple_of(8) - base;
                    let first = base + align - self.base;
                    let (words, _) = haystack.get(align..).unwrap_or_default().as_chunks::<8>();
                    entries.extend(words.iter().enumerate().filter_map(|(i, &word)| {
                        let target = usize::from_le_bytes(word).wrapping_sub(self.base);
                        (target < self.size).then_some((target as u64) << 32 | (first + i * 8) as u64)
                    }));
                }
                radix_sort_by_high32(&mut entries);
                entries.shrink_to_fit();
                Arc::new(entries)
            })
            .clone()
    }

    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub fn relative_refs(&self, target: usize) -> Vec<usize> {
        let search = || {
            let mut hits = Vec::new();
            for (base, haystack) in self.slices(&self.literals) {
                let align = base.next_multiple_of(4) - base;
                let (words, _) = haystack.get(align..).unwrap_or_default().as_chunks::<4>();
                hits.extend(words.iter().enumerate().filter_map(|(i, &word)| {
                    let slot = base + align + i * 4;
                    (slot.wrapping_add_signed(i32::from_le_bytes(word) as isize) == target).then_some(slot)
                }));
            }
            hits.retain(|&at| self.is_relative_slot(at, target));
            hits
        };
        match target.checked_sub(self.base).filter(|&offset| offset < self.size) {
            Some(offset) if self.build.is_ok() => self.answered(Query::RelativeSlot(offset as u32), search),
            _ => search(),
        }
    }

    pub fn literal_slice_refs(&self, text: &[u8]) -> Vec<usize> {
        if text.is_empty() {
            return Vec::new();
        }
        self.answered(Query::LiteralSlice(text.to_vec()), || {
            let mut refs = Vec::new();
            for target in self.search(text) {
                for slot in self.search_pointer_slots(target) {
                    if self.read_uint(slot + 8, 8) == Some(text.len()) && self.is_literal_slice(slot, text) {
                        refs.push(slot);
                    }
                }
            }
            refs.sort_unstable();
            refs.dedup();
            refs
        })
    }

    // `core::panic::Location` structs whose file path ends with `file`.
    #[allow(dead_code)]
    pub fn locations_at_column(&self, file: &[u8], col: u32) -> Vec<usize> {
        let search = || {
            let mut out = Vec::new();
            if !self.read_only_pointers.is_empty() {
                let columns = self.location_columns();
                let from = columns.partition_point(|&entry| entry >> 32 < col as u64);
                let to = columns.partition_point(|&entry| entry >> 32 <= col as u64);
                out.extend(
                    columns[from..to]
                        .iter()
                        .map(|&entry| self.base + entry as u32 as usize)
                        .filter(|&at| self.is_location(at, file, Some(col))),
                );
            }
            for (base, haystack) in self.slices(&self.pointers) {
                if self.is_read_only_pointer_slice(base, haystack) {
                    continue;
                }
                let first = base.next_multiple_of(8) - base;
                for offset in (first..haystack.len().saturating_sub(23)).step_by(8) {
                    if haystack[offset + 20..offset + 24] == col.to_le_bytes()
                        && self.is_location(base + offset, file, Some(col))
                    {
                        out.push(base + offset);
                    }
                }
            }
            out.sort_unstable();
            out.dedup();
            out
        };
        if self.build.is_err() {
            return search();
        }
        self.answered(Query::Column(col, file.to_vec()), search)
    }

    fn is_read_only_literal_slice(&self, base: usize, haystack: &[u8]) -> bool {
        self.read_only_literals
            .iter()
            .any(|&(start, end)| self.base + start == base && end - start == haystack.len())
    }

    fn is_read_only_pointer_slice(&self, base: usize, haystack: &[u8]) -> bool {
        self.read_only_pointers
            .iter()
            .any(|&(start, end)| self.base + start == base && end - start == haystack.len())
    }

    fn location_columns(&self) -> Arc<Vec<u64>> {
        let mut columns = self
            .index
            .location_columns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        columns
            .get_or_insert_with(|| {
                let mut entries = Vec::new();
                for (base, haystack) in self.slices(&self.read_only_pointers) {
                    let align = base.next_multiple_of(8) - base;
                    let first = base + align - self.base;
                    let (words, _) = haystack.get(align..).unwrap_or_default().as_chunks::<8>();
                    // Index possible Location records by column. The query still validates the actual path.
                    entries.extend(words.windows(3).enumerate().filter_map(|(i, words)| {
                        let pointer = usize::from_le_bytes(words[0]).wrapping_sub(self.base);
                        let len = usize::from_le_bytes(words[1]);
                        let line_and_column = u64::from_le_bytes(words[2]);
                        (pointer <= self.size && len <= self.size - pointer && line_and_column as u32 != 0)
                            .then_some((line_and_column & 0xffff_ffff_0000_0000) | (first + i * 8) as u64)
                    }));
                }
                radix_sort_by_high32(&mut entries);
                entries.shrink_to_fit();
                Arc::new(entries)
            })
            .clone()
    }

    pub fn locations_in_file(&self, file: &[u8]) -> Vec<usize> {
        let search = || {
            let name = file.rsplit(|&byte| path_separator(byte)).next().unwrap_or(file);
            let mut ends: Vec<usize> = self
                .search(name)
                .into_iter()
                .filter_map(|at| {
                    let end = at + name.len();
                    let suffix = self.read(end.checked_sub(file.len())?, file.len())?;
                    path_ends_with_file(suffix, file).then_some(end)
                })
                .collect();
            if ends.is_empty() {
                return Vec::new();
            }
            ends.sort_unstable();
            ends.dedup();
            let mut out = Vec::new();
            if !self.read_only_pointers.is_empty() {
                let columns = self.location_columns();
                // Whole-file queries accept any nonzero column.
                let first_nonzero = columns.partition_point(|&entry| entry >> 32 == 0);
                out.extend(columns[first_nonzero..].iter().filter_map(|&entry| {
                    let at = self.base + entry as u32 as usize;
                    let bytes = self.read(at, 16)?;
                    let (&ptr, &len) = (bytes.first_chunk::<8>()?, bytes[8..].first_chunk::<8>()?);
                    let end = usize::from_le_bytes(ptr).wrapping_add(usize::from_le_bytes(len));
                    (ends.binary_search(&end).is_ok() && self.is_location(at, file, None)).then_some(at)
                }));
            }
            for (base, haystack) in self.slices(&self.pointers) {
                if self.is_read_only_pointer_slice(base, haystack) {
                    continue;
                }
                let first = base.next_multiple_of(8) - base;
                let Some(words) = haystack.get(first..).map(|aligned| aligned.as_chunks::<8>().0) else {
                    continue;
                };
                out.extend(words.windows(3).enumerate().filter_map(|(i, words)| {
                    let at = base + first + i * 8;
                    let end = usize::from_le_bytes(words[0]).wrapping_add(usize::from_le_bytes(words[1]));
                    (ends.binary_search(&end).is_ok() && self.is_location(at, file, None)).then_some(at)
                }));
            }
            out.sort_unstable();
            out.dedup();
            out
        };
        if self.build.is_err() {
            return search();
        }
        self.answered(Query::File(file.to_vec()), search)
    }

    #[allow(dead_code)]
    pub fn column_refs(&self, file: &[u8], col: u32) -> Vec<usize> {
        self.locations_at_column(file, col)
            .into_iter()
            .flat_map(|at| self.lea_refs(at))
            .collect()
    }

    #[allow(dead_code)]
    pub fn functions_at_column(&self, file: &[u8], col: u32) -> Vec<(usize, usize)> {
        self.functions_loading(self.locations_at_column(file, col))
    }

    pub fn functions_in_file(&self, file: &[u8]) -> Vec<(usize, usize)> {
        self.functions_loading(self.locations_in_file(file))
    }

    fn functions_loading(&self, locations: Vec<usize>) -> Vec<(usize, usize)> {
        let mut functions: Vec<(usize, usize)> = locations
            .into_iter()
            .flat_map(|at| self.lea_refs(at))
            .filter_map(|site| self.function_bounds(site))
            .collect();
        functions.sort_unstable();
        functions.dedup();
        functions
    }

    // A column moves whenever its line is edited, so `check` alone has to single out the answer in the whole file.
    pub fn choose_in_file<T: PartialEq>(
        &self,
        files: &[&[u8]],
        col: u32,
        survivors: Survivors,
        check: impl FnMut((usize, usize)) -> Result<T, String>,
    ) -> Chosen<T> {
        self.choose_by_location(
            files,
            col,
            survivors,
            |locations| self.functions_loading(locations),
            check,
        )
    }

    pub fn choose_site_in_file<T: PartialEq>(
        &self,
        files: &[&[u8]],
        col: u32,
        survivors: Survivors,
        check: impl FnMut(usize) -> Result<T, String>,
    ) -> Chosen<T> {
        self.choose_by_location(
            files,
            col,
            survivors,
            |locations| locations.into_iter().flat_map(|at| self.lea_refs(at)).collect(),
            check,
        )
    }

    fn choose_by_location<C, T: PartialEq>(
        &self,
        files: &[&[u8]],
        col: u32,
        survivors: Survivors,
        candidates: impl Fn(Vec<usize>) -> Vec<C>,
        mut check: impl FnMut(C) -> Result<T, String>,
    ) -> Chosen<T> {
        let at_column = files
            .iter()
            .flat_map(|file| candidates(self.locations_at_column(file, col)));
        match choose(at_column, survivors, &mut check) {
            Chosen::One(found) => Chosen::One(found),
            _ => choose(
                files.iter().flat_map(|file| candidates(self.locations_in_file(file))),
                survivors,
                check,
            ),
        }
    }

    pub(crate) fn is_location(&self, at: usize, file: &[u8], col: Option<u32>) -> bool {
        let int = |addr: usize| {
            self.read(addr, 8)
                .map(|bytes| usize::from_le_bytes(bytes.try_into().unwrap()))
        };
        at.is_multiple_of(8)
            && !self
                .code
                .is_some_and(|(start, end)| (self.base + start..self.base + end).contains(&at))
            && self.read_uint(at + 16, 4).is_some_and(|line| line != 0)
            && self
                .read_uint(at + 20, 4)
                .is_some_and(|column| col.map_or(column != 0, |col| column == col as usize))
            && int(at)
                .zip(int(at + 8))
                .and_then(|(ptr, len)| self.read(ptr, len))
                .is_some_and(|path| path_ends_with_file(path, file))
    }

    #[allow(dead_code)]
    pub fn macho_got_symbol(&self, symbol: &[u8]) -> Option<usize> {
        if symbol == b"___chkstk_darwin" {
            return *self
                .index
                .darwin_chkstk
                .get_or_init(|| self.macho_got_symbol_uncached(symbol));
        }
        self.macho_got_symbol_uncached(symbol)
    }

    fn macho_got_symbol_uncached(&self, symbol: &[u8]) -> Option<usize> {
        const LC_SYMTAB: usize = 0x2;
        const LC_DYSYMTAB: usize = 0xb;
        const LC_SEGMENT_64: usize = 0x19;
        const S_NON_LAZY_SYMBOL_POINTERS: usize = 6;
        if self.read(self.base, 4) != Some(&0xfeedfacfu32.to_le_bytes()[..]) {
            return None;
        }
        let int = |offset: usize, len: usize| -> Option<usize> {
            let bytes = self.read(self.base + offset, len)?;
            let mut raw = [0u8; 8];
            raw[..len].copy_from_slice(bytes);
            Some(usize::from_le_bytes(raw))
        };
        let ncmds = int(0x10, 4)?;
        let sizeofcmds = int(0x14, 4)?;
        let cmds_end = 0x20usize.checked_add(sizeofcmds)?.min(self.size);
        let mut header = 0x20usize;
        let mut text_vm: Option<usize> = None;
        let mut files: Vec<(usize, usize, usize)> = Vec::new();
        let mut got_sections: Vec<(usize, usize, usize)> = Vec::new();
        let mut symtab: Option<(usize, usize, usize, usize)> = None;
        let mut indirect: Option<(usize, usize)> = None;
        for _ in 0..ncmds {
            if cmds_end.saturating_sub(header) < 8 {
                break;
            }
            let (kind, len) = (int(header, 4)?, int(header + 4, 4)?);
            let next_header = header.checked_add(len)?;
            if len < 8 || next_header > cmds_end {
                break;
            }
            match kind {
                LC_SYMTAB if len >= 24 => {
                    symtab = Some((
                        int(header + 8, 4)?,
                        int(header + 12, 4)?,
                        int(header + 16, 4)?,
                        int(header + 20, 4)?,
                    ));
                }
                LC_DYSYMTAB if len >= 0x40 => {
                    indirect = Some((int(header + 0x38, 4)?, int(header + 0x3c, 4)?));
                }
                LC_SEGMENT_64
                    if len >= 0x48
                        && self.base.checked_add(header + 8).and_then(|a| self.read(a, 16))
                            != Some(b"__PAGEZERO\0\0\0\0\0\0") =>
                {
                    let (vaddr, offset, filesz, nsects) = (
                        int(header + 0x18, 8)?,
                        int(header + 0x28, 8)?,
                        int(header + 0x30, 8)?,
                        int(header + 0x40, 4)?,
                    );
                    let rva = vaddr.checked_sub(*text_vm.get_or_insert(vaddr))?;
                    files.push((offset, filesz, rva));
                    for i in 0..nsects {
                        let Some(section) = i
                            .checked_mul(0x50)
                            .and_then(|off| header.checked_add(0x48)?.checked_add(off))
                        else {
                            break;
                        };
                        if section.checked_add(0x50).is_none_or(|end| end > next_header) {
                            break;
                        }
                        let flags = int(section + 0x40, 4)?;
                        if flags & 0xff == S_NON_LAZY_SYMBOL_POINTERS {
                            let (addr, size, reserved1) = (
                                int(section + 0x20, 8)?,
                                int(section + 0x28, 8)?,
                                int(section + 0x44, 4)?,
                            );
                            if let Some(sec_rva) = addr.checked_sub(*text_vm.as_ref()?) {
                                got_sections.push((sec_rva, size, reserved1));
                            }
                        }
                    }
                }
                _ => {}
            }
            header = next_header;
        }
        let (symoff, nsyms, stroff, strsize) = symtab?;
        let (indoff, nind) = indirect?;
        let file_to_va = |file_off: usize| -> Option<usize> {
            files
                .iter()
                .find(|&&(off, filesz, _)| {
                    off.checked_add(filesz)
                        .is_some_and(|end| (off..end).contains(&file_off))
                })
                .and_then(|&(off, _, rva)| self.base.checked_add(rva)?.checked_add(file_off.checked_sub(off)?))
        };
        let sym_base = file_to_va(symoff)?;
        let str_base = file_to_va(stroff)?;
        let ind_base = file_to_va(indoff)?;
        for (sec_rva, size, reserved1) in got_sections {
            for i in 0..(size / 8) {
                let idx_pos = reserved1.checked_add(i)?;
                if idx_pos >= nind {
                    break;
                }
                let ind_addr = idx_pos.checked_mul(4).and_then(|o| ind_base.checked_add(o))?;
                let sym_idx = u32::from_le_bytes(self.read(ind_addr, 4)?.try_into().ok()?) as usize;
                if sym_idx >= nsyms {
                    continue;
                }
                let sym_addr = sym_idx.checked_mul(16).and_then(|o| sym_base.checked_add(o))?;
                let strx = u32::from_le_bytes(self.read(sym_addr, 4)?.try_into().ok()?) as usize;
                let Some(str_end) = strx.checked_add(symbol.len()) else {
                    continue;
                };
                if str_end >= strsize {
                    continue;
                }
                let str_addr = str_base.checked_add(strx)?;
                if self
                    .read(str_addr, symbol.len().checked_add(1)?)
                    .is_some_and(|bytes| &bytes[..symbol.len()] == symbol && bytes[symbol.len()] == 0)
                {
                    return i
                        .checked_mul(8)
                        .and_then(|o| sec_rva.checked_add(o))
                        .and_then(|o| self.base.checked_add(o));
                }
            }
        }
        None
    }

    pub fn function_start(&self, addr: usize) -> Option<usize> {
        self.function_bounds(addr).map(|(start, _)| start)
    }

    fn macho_function_starts(&self) -> Option<Arc<Vec<u32>>> {
        let (start, len) = self.unwind?;
        if self.read(self.base, 4) != Some(&0xfeedfacfu32.to_le_bytes()[..]) {
            return None;
        }
        let guard = self.index.functions.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.as_ref() {
            return Some(existing.clone());
        }
        drop(guard);
        let data = self.read(self.base + start, len).unwrap_or_default();
        let mut out = Vec::with_capacity(data.len() / 2);
        let mut function = 0u32;
        let mut i = 0usize;
        while i < data.len() {
            let b0 = data[i];
            if b0 < 0x80 {
                if b0 == 0 {
                    break;
                }
                let Some(next) = function.checked_add(u32::from(b0)) else {
                    break;
                };
                function = next;
                out.push(next);
                i += 1;
                continue;
            }
            if let Some(&b1) = data.get(i + 1)
                && b1 < 0x80
            {
                let delta = u32::from(b0 & 0x7f) | (u32::from(b1) << 7);
                let Some(next) = function.checked_add(delta) else {
                    break;
                };
                function = next;
                out.push(next);
                i += 2;
                continue;
            }
            let (mut delta, mut shift) = (u64::from(b0 & 0x7f), 7u32);
            i += 1;
            let mut done = false;
            while i < data.len() {
                if shift >= 64 {
                    break;
                }
                let byte = data[i];
                i += 1;
                let Some(part) = u64::from(byte & 0x7f).checked_shl(shift) else {
                    break;
                };
                delta |= part;
                shift += 7;
                if byte & 0x80 == 0 {
                    done = true;
                    break;
                }
            }
            if !done || delta == 0 {
                break;
            }
            let Ok(delta) = u32::try_from(delta) else {
                break;
            };
            let Some(next) = function.checked_add(delta) else {
                break;
            };
            function = next;
            out.push(next);
        }
        let arc = Arc::new(out);
        let mut guard = self.index.functions.lock().unwrap_or_else(PoisonError::into_inner);
        Some(guard.get_or_insert_with(|| arc.clone()).clone())
    }

    pub fn function_bounds(&self, addr: usize) -> Option<(usize, usize)> {
        let (start, len) = self.unwind?;
        if let Some(starts) = self.macho_function_starts() {
            let i = starts
                .partition_point(|&function| self.base + function as usize <= addr)
                .checked_sub(1)?;
            let mut end = self.base
                + starts
                    .get(i + 1)
                    .map(|&next| next as usize)
                    .or(self.code.map(|(_, end)| end))?;
            if let Some((offset, size)) = self.data_in_code
                && let Some(data) = self.read(self.base + offset, size)
            {
                let entries = data.as_chunks::<8>().0;
                let at = |entry: &[u8; 8]| self.base + u32::from_le_bytes(entry[..4].try_into().unwrap()) as usize;
                let count = entries.partition_point(|entry| at(entry) < end);
                for entry in entries[..count].iter().rev() {
                    if at(entry) < self.base + starts[i] as usize {
                        break;
                    }
                    let after = at(entry) + u16::from_le_bytes([entry[4], entry[5]]) as usize;
                    let padding = self.read(after, end.checked_sub(after)?)?;
                    if !Decoder::new(64, padding, DecoderOptions::NONE)
                        .into_iter()
                        .all(|ins| ins.mnemonic() == Mnemonic::Nop)
                    {
                        break;
                    }
                    end = at(entry);
                }
            }
            // The linker pads some functions with zero words.
            while self.arm64 && end > addr && self.read(end - 4, 4) == Some(&[0; 4]) {
                end -= 4;
            }
            return (addr < end).then_some((self.base + starts[i] as usize, end));
        }
        let at = self.base + start;
        let int = |addr: usize, len: usize| self.read_uint(addr, len);
        let elf = self.read(self.base, 4) == Some(&b"\x7fELF"[..]);
        // .eh_frame_hdr must use the usual pcrel/udata4/datarel sdata4 encodings.
        if elf && self.read(at, 4)? != [1, 0x1b, 0x03, 0x3b] {
            return None;
        }
        let (table, stride, count) = if elf {
            (at + 12, 8, int(at + 8, 4)?)
        } else {
            let stride = if self.arm64 { 8 } else { 12 };
            (at, stride, len / stride)
        };
        let begin = |i: usize| {
            let value = int(table + i * stride, 4)?;
            Some(if elf {
                at.wrapping_add(value as u32 as i32 as usize)
            } else {
                self.base + value
            })
        };
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = (low + high) / 2;
            if begin(middle)? <= addr {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        let index = low.checked_sub(1)?;
        let function = begin(index)?;
        let end = if elf {
            let fde = at.wrapping_add(int(table + index * 8 + 4, 4)? as u32 as i32 as usize);
            let pc = (fde + 8).wrapping_add(int(fde + 8, 4)? as u32 as i32 as usize);
            (pc == function).then_some(function + int(fde + 12, 4)?)?
        } else if self.arm64 {
            let unwind = int(table + index * 8 + 4, 4)?;
            let words = match unwind & 3 {
                0 => int(self.base + unwind, 4)? & 0x3ffff,
                1 | 2 => (unwind >> 2) & 0x7ff,
                _ => return None,
            };
            function.checked_add(words * 4)?
        } else {
            self.base + int(table + index * 12 + 4, 4)?
        };
        (addr < end).then_some((function, end))
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn callers(&self, target: usize) -> Vec<usize> {
        let mut callers = self.call_refs(target);
        callers.extend(self.through_slots(target, Branch::Call));
        callers
    }

    pub fn call_refs_within(&self, target: usize, limit: u32) -> Bounded {
        self.bounded(Query::CallsOver, target, limit, |max| {
            self.refs_where(Reference::Call, target, ReferenceLimit::Proof(max), |_| true)
        })
    }

    pub fn callers_within(&self, target: usize, limit: u32) -> Bounded {
        self.bounded(Query::CallersOver, target, limit, |max| {
            let mut sites = self.refs_where(Reference::Call, target, ReferenceLimit::Proof(max), |_| true);
            let mut through_slots = self.slot_sites(target, Branch::Call, max - sites.len());
            through_slots.sort_unstable();
            sites.extend(through_slots);
            sites
        })
    }

    pub fn only_caller(&self, target: usize) -> Option<usize> {
        match self.callers_within(target, 1) {
            Bounded::Within(sites) => sites.first().copied(),
            Bounded::Over => None,
        }
    }

    fn bounded(
        &self,
        over: fn(u32, u32) -> Query,
        target: usize,
        limit: u32,
        sites: impl FnOnce(usize) -> Vec<usize>,
    ) -> Bounded {
        let limit_sites = limit as usize;
        let over = target
            .checked_sub(self.base)
            .filter(|&rva| rva < self.size && self.code.is_some())
            .map(|rva| over(rva as u32, limit));
        if over
            .as_ref()
            .and_then(|over| self.recall(over))
            .is_some_and(|proof| proof.len() > limit_sites)
        {
            return Bounded::Over;
        }
        let mut sites = sites(limit_sites + 1);
        if sites.len() <= limit_sites {
            if let Some(over) = over {
                self.forget(&over);
            }
            return Bounded::Within(sites);
        }
        if let Some(over) = over {
            sites.sort_unstable();
            self.remember(over, &sites);
        }
        Bounded::Over
    }

    // Sorted x86 sites that branch to `target` through a pointer slot holding it, none on arm64.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn through_slots(&self, target: usize, branch: Branch) -> Vec<usize> {
        let mut sites = self.slot_sites(target, branch, usize::MAX);
        sites.sort_unstable();
        sites
    }

    fn slot_sites(&self, target: usize, branch: Branch, max: usize) -> Vec<usize> {
        let mut sites = Vec::new();
        if self.arm64 {
            return sites;
        }
        for slot in self.pointer_refs(target) {
            let left = max - sites.len();
            if left == 0 {
                break;
            }
            sites.extend(
                self.refs_where(Reference::Indirect, slot, ReferenceLimit::First(left), |site| {
                    self.slot_branch(site, branch).is_some()
                }),
            );
        }
        sites
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn try_read_i32(&self, addr: usize) -> Option<i32> {
        Some(i32::from_le_bytes(self.read(addr, 4)?.try_into().ok()?))
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn read_i32(&self, addr: usize) -> i32 {
        self.try_read_i32(addr).unwrap_or(0)
    }

    /// # Safety
    ///
    /// `addr..addr + bytes.len()` must be this image's code and stay valid code.
    pub unsafe fn write(&self, addr: usize, bytes: &[u8]) -> bool {
        sys::write_code(addr, bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Survivors {
    One,
    Agree,
}

#[derive(Debug, PartialEq)]
pub enum Chosen<T> {
    One(T),
    Ambiguous(usize),
    Refused { candidates: usize, last: String },
    NoCandidates,
}

impl<T> Chosen<T> {
    pub fn named(self, name: &str) -> Result<T, String> {
        match self {
            Chosen::One(found) => Ok(found),
            Chosen::Ambiguous(survivors) => Err(format!("{name} not unique ({survivors} matches)")),
            Chosen::Refused { candidates, last } => {
                Err(format!("{name} not found ({candidates} candidates, last: {last})"))
            }
            Chosen::NoCandidates => Err(format!("{name} not found (no candidates)")),
        }
    }
}

pub fn choose<C, T: PartialEq>(
    candidates: impl IntoIterator<Item = C>,
    survivors: Survivors,
    mut check: impl FnMut(C) -> Result<T, String>,
) -> Chosen<T> {
    let (mut found, mut tried, mut last) = (Vec::new(), 0, None);
    for candidate in candidates {
        tried += 1;
        match check(candidate) {
            Ok(value) => found.push(value),
            Err(reason) => last = Some(reason),
        }
    }
    let count = found.len();
    let Some(first) = found.pop() else {
        return last.map_or(Chosen::NoCandidates, |last| Chosen::Refused {
            candidates: tried,
            last,
        });
    };
    match survivors {
        Survivors::One if found.is_empty() => Chosen::One(first),
        Survivors::Agree if found.iter().all(|other| *other == first) => Chosen::One(first),
        Survivors::One | Survivors::Agree => Chosen::Ambiguous(count),
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::Image;
    use std::io::{Read, Seek, SeekFrom};

    pub fn load(variable: &str) -> Option<(Vec<u64>, Image)> {
        let Ok(path) = std::env::var(variable) else {
            println!("{variable} is not set, skipping");
            return None;
        };
        let mut file = std::fs::File::open(path).unwrap();
        let mut head = vec![0u8; 0x10000];
        file.read_exact(&mut head).unwrap();
        let int = |bytes: &[u8], at: usize, len: usize| super::little_endian(bytes, at, len).unwrap();
        let (mut pieces, mut dynamic, mut relocs, mut size) = (Vec::new(), None, None, 0);
        let mut fixups = Vec::new();
        if head.starts_with(&[0xcf, 0xfa, 0xed, 0xfe]) {
            let (mut text, mut header) = (None, 0x20);
            for _ in 0..int(&head, 0x10, 4) {
                match int(&head, header, 4) {
                    0x19 if !head[header + 8..].starts_with(b"__PAGEZERO\0") => {
                        let vaddr = int(&head, header + 0x18, 8);
                        let rva = vaddr - *text.get_or_insert(vaddr);
                        pieces.push((int(&head, header + 0x28, 8), rva, int(&head, header + 0x30, 8)));
                        size = size.max(rva + int(&head, header + 0x20, 8));
                    }
                    0x80000034 => {
                        fixups = vec![0u8; int(&head, header + 12, 4)];
                        file.seek(SeekFrom::Start(int(&head, header + 8, 4) as u64)).unwrap();
                        file.read_exact(&mut fixups).unwrap();
                    }
                    _ => {}
                }
                header += int(&head, header + 4, 4);
            }
        } else if head.starts_with(b"MZ") {
            let pe = int(&head, 0x3c, 4);
            size = int(&head, pe + 0x50, 4);
            relocs = Some((
                int(&head, pe + 0x30, 8),
                int(&head, pe + 0xb0, 4),
                int(&head, pe + 0xb4, 4),
            ));
            pieces.push((0, 0, int(&head, pe + 0x54, 4)));
            let sections = pe + 0x18 + int(&head, pe + 0x14, 2);
            for section in (0..int(&head, pe + 6, 2)).map(|i| sections + i * 40) {
                let len = int(&head, section + 16, 4).min(int(&head, section + 8, 4));
                pieces.push((int(&head, section + 20, 4), int(&head, section + 12, 4), len));
            }
        } else {
            for header in (0..int(&head, 0x38, 2)).map(|i| int(&head, 0x20, 8) + i * 56) {
                let vaddr = int(&head, header + 0x10, 8);
                match int(&head, header, 4) {
                    1 => {
                        pieces.push((int(&head, header + 8, 8), vaddr, int(&head, header + 0x20, 8)));
                        size = size.max(vaddr + int(&head, header + 0x28, 8));
                    }
                    2 => dynamic = Some((vaddr, int(&head, header + 0x28, 8))),
                    _ => {}
                }
            }
        }
        let mut memory = vec![0u64; size.div_ceil(8) + 0x800];
        // adrp computes pages from the code address, so the base must be page aligned.
        let align = memory.as_ptr().align_offset(0x4000);
        // SAFETY: the allocation holds at least `size` bytes past the aligned start.
        let bytes = unsafe { std::slice::from_raw_parts_mut(memory.as_mut_ptr().add(align).cast::<u8>(), size) };
        for (offset, rva, len) in pieces {
            file.seek(SeekFrom::Start(offset as u64)).unwrap();
            file.read_exact(&mut bytes[rva..rva + len]).unwrap();
        }
        let base = bytes.as_ptr() as usize;
        if let Some((preferred, mut block, end)) = relocs.map(|(preferred, at, len)| (preferred, at, at + len)) {
            while block < end {
                let (page, next) = (int(bytes, block, 4), block + int(bytes, block + 4, 4));
                for entry in (block + 8..next).step_by(2) {
                    let (kind, offset) = (int(bytes, entry, 2) >> 12, page + (int(bytes, entry, 2) & 0xfff));
                    if kind != 10 {
                        continue;
                    }
                    let value = int(bytes, offset, 8).wrapping_sub(preferred).wrapping_add(base);
                    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
                }
                block = next;
            }
        }
        if let Some((at, len)) = dynamic {
            let tag = |bytes: &[u8], wanted: usize| {
                (at..at + len)
                    .step_by(16)
                    .find(|&entry| int(bytes, entry, 8) == wanted)
                    .map(|entry| int(bytes, entry + 8, 8))
            };
            let (rela, rela_size) = (tag(bytes, 7).unwrap(), tag(bytes, 8).unwrap());
            for entry in (rela..rela + rela_size).step_by(24) {
                if matches!(int(bytes, entry + 8, 4), 8 | 1027) {
                    let (offset, value) = (int(bytes, entry, 8), base.wrapping_add(int(bytes, entry + 16, 8)));
                    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
                }
            }
        }
        if !fixups.is_empty() {
            let starts = int(&fixups, 4, 4);
            for segment in (0..int(&fixups, starts, 4)).map(|i| int(&fixups, starts + 4 + i * 4, 4)) {
                if segment == 0 {
                    continue;
                }
                let at = starts + segment;
                assert_eq!(int(&fixups, at + 6, 2), 6, "only DYLD_CHAINED_PTR_64_OFFSET is handled");
                let (page_size, offset) = (int(&fixups, at + 4, 2), int(&fixups, at + 8, 8));
                for page in 0..int(&fixups, at + 20, 2) {
                    let start = int(&fixups, at + 22 + page * 2, 2);
                    if start == 0xffff {
                        continue;
                    }
                    let mut slot = offset + page * page_size + start;
                    loop {
                        let raw = int(bytes, slot, 8);
                        let value = if raw >> 63 == 0 {
                            (base + (raw & 0xf_ffff_ffff)) | ((raw >> 36 & 0xff) << 56)
                        } else {
                            0
                        };
                        bytes[slot..slot + 8].copy_from_slice(&value.to_le_bytes());
                        if raw >> 51 & 0xfff == 0 {
                            break;
                        }
                        slot += (raw >> 51 & 0xfff) * 4;
                    }
                }
            }
        }
        Some((memory, Image::loaded(base, size)))
    }
}

#[cfg(test)]
mod tests {
    use super::testing::load;
    use crate::utils::pins::Pins;

    #[test]
    fn finds_locations_by_column_on_any_line() {
        let Some((_memory, image)) = load("EQUICORD_TEST_PE") else {
            return;
        };
        let at_column = |file: &[u8], col: u32| {
            image
                .locations_at_column(file, col)
                .into_iter()
                .map(|at| at - image.base)
                .collect::<Vec<_>>()
        };
        let found = at_column(b"ops\\messages.rs", 79);
        assert_eq!(found.len(), 1);
        assert_eq!(at_column(b"messages.rs", 79), found);
        assert_eq!(at_column(b"ops/messages.rs", 79), found);
        assert!(at_column(b"ops\\messages.rs", 78).is_empty());
        Pins::open(&image, "image.messages_location").address("column_79", image.base + found[0]);
    }

    #[test]
    fn locates_typing_entry_through_its_location() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = load(variable) else {
                continue;
            };
            let locations = image.locations_at_column(b"ops/typing.rs", 14);
            assert_eq!(locations.len(), 1);
            let refs = image.lea_refs(locations[0]);
            assert_eq!(refs.len(), 1);
            let (start, end) = image.function_bounds(refs[0]).unwrap();
            let mut pins = Pins::open(&image, "image.typing_location");
            pins.address("location", locations[0]);
            pins.address("lea", refs[0]);
            pins.address("function", start);
            drop(pins);
            let file = usize::from_le_bytes(image.read(locations[0], 8).unwrap().try_into().unwrap());
            assert!(image.pointer_refs(file).contains(&locations[0]));
            let &(site, target) = image
                .calls_in(start, end)
                .iter()
                .find(|&&(site, _)| site > refs[0])
                .unwrap();
            assert!(image.call_refs(target).contains(&site));
        }
    }

    #[test]
    fn intel_macho_keeps_the_zero_displacement_of_a_trailing_nop() {
        let mut bytes = [0u8; 32];
        bytes[..4].copy_from_slice(&0xfeedfacfu32.to_le_bytes());
        bytes[4..6].copy_from_slice(&[16, 16]);
        bytes[23..].copy_from_slice(&[0x66, 0x0f, 0x1f, 0x84, 0, 0, 0, 0, 0]);
        let base = bytes.as_ptr() as usize;
        let mut image = super::Image::new(base, bytes.len());
        image.unwind = Some((4, 2));
        assert_eq!(image.function_bounds(base + 16), Some((base + 16, base + 32)));
    }

    #[test]
    fn macho_bounds_exclude_trailing_tables_but_keep_code_after_data() {
        let mut bytes = [0u8; 96];
        bytes[..4].copy_from_slice(&0xfeedfacfu32.to_le_bytes());
        bytes[4..7].copy_from_slice(&[32, 16, 16]);
        bytes[8..16].copy_from_slice(&[40, 0, 0, 0, 4, 0, 4, 0]);
        bytes[16..24].copy_from_slice(&[56, 0, 0, 0, 4, 0, 4, 0]);
        bytes[39] = 0xc3;
        bytes[44..48].fill(0x90);
        bytes[60..64].fill(0xc3);
        let base = bytes.as_ptr() as usize;
        let mut image = super::Image::new(base, bytes.len());
        image.unwind = Some((4, 3));
        image.data_in_code = Some((8, 16));
        assert_eq!(image.function_bounds(base + 32), Some((base + 32, base + 40)));
        assert_eq!(image.function_bounds(base + 40), None);
        assert_eq!(image.function_bounds(base + 60), Some((base + 48, base + 64)));
    }

    #[test]
    fn find_reads_literal_sections_and_skips_code_and_unwind_data() {
        let mut memory = vec![0u8; 0x4000];
        let mut put = |at: usize, bytes: &[u8]| memory[at..at + bytes.len()].copy_from_slice(bytes);
        put(0x3c, &0x80u32.to_le_bytes());
        put(0x80, b"PE\0\0");
        put(0x86, &3u16.to_le_bytes());
        put(0x94, &0xf0u16.to_le_bytes());
        put(0x9c, &0x1000u32.to_le_bytes());
        put(0xac, &0x1000u32.to_le_bytes());
        for (i, (name, start, flags)) in [
            (b".text\0\0\0", 0x1000u32, 0x6000_0020u32),
            (b".rdata\0\0", 0x2000, 0x4000_0040),
            (b".pdata\0\0", 0x3000, 0x4000_0040),
        ]
        .into_iter()
        .enumerate()
        {
            let header = 0x188 + i * 40;
            put(header, name);
            put(header + 8, &0x1000u32.to_le_bytes());
            put(header + 12, &start.to_le_bytes());
            put(header + 36, &flags.to_le_bytes());
            put(start as usize + 0x100, b"anchor");
        }
        let image = super::Image::loaded(memory.as_ptr() as usize, memory.len());
        assert_eq!(image.find(b"anchor"), [image.base + 0x2100]);
        assert_eq!(image.code().unwrap().find(b"anchor"), [image.base + 0x1100]);
    }

    fn amd64_image(anchor_at: usize) -> Vec<u8> {
        let mut memory = vec![0u8; 0x3000];
        let mut put = |at: usize, bytes: &[u8]| memory[at..at + bytes.len()].copy_from_slice(bytes);
        put(0x3c, &0x80u32.to_le_bytes());
        put(0x80, b"PE\0\0");
        put(0x84, &0x8664u16.to_le_bytes());
        put(0x86, &2u16.to_le_bytes());
        put(0x88, &0x6000_0001u32.to_le_bytes());
        put(0x94, &0xf0u16.to_le_bytes());
        put(0x9c, &0x1000u32.to_le_bytes());
        put(0xac, &0x1000u32.to_le_bytes());
        put(0xd0, &0x3000u32.to_le_bytes());
        for (i, (name, start, flags)) in [
            (b".text\0\0\0", 0x1000u32, 0x6000_0020u32),
            (b".rdata\0\0", 0x2000, 0x4000_0040),
        ]
        .into_iter()
        .enumerate()
        {
            let header = 0x188 + i * 40;
            put(header, name);
            put(header + 8, &0x1000u32.to_le_bytes());
            put(header + 12, &start.to_le_bytes());
            put(header + 36, &flags.to_le_bytes());
        }
        put(anchor_at, b"anchor");
        let lea_to_anchor = (anchor_at as i32 - 0x1047).to_le_bytes();
        put(0x1040, &[0x48, 0x8D, 0x05]);
        put(0x1043, &lea_to_anchor);
        memory
    }

    fn loaded(memory: &mut [u8]) -> super::Image {
        let base = memory.as_ptr() as usize;
        memory[0x2208..0x2210].copy_from_slice(&(base + 0x2100).to_le_bytes());
        super::Image::loaded(base, memory.len())
    }

    #[test]
    fn literal_filter_preserves_boundary_matches_and_reads_modified_blocks() {
        let mut memory = amd64_image(0x2100);
        let first = 0x2000;
        let edge = first + super::LITERAL_BLOCK_BYTES;
        let size = edge + super::LITERAL_BLOCK_BYTES + 0x1000;
        memory.resize(size, 0);
        memory[0xd0..0xd4].copy_from_slice(&(size as u32).to_le_bytes());
        memory[0x1b8..0x1bc].copy_from_slice(&((size - first) as u32).to_le_bytes());
        let anchor = b"visible native anchor";
        let old = b"AbcTestSeven";
        let new = b"AbcTweakFour";
        let start = edge - 4;
        memory[0x2500..0x2500 + anchor.len()].copy_from_slice(anchor);
        memory[start..start + old.len()].copy_from_slice(old);
        memory[edge + 0x80..edge + 0x84].copy_from_slice(&[0, 0x81, 0xff, 0xff]);
        let mut image = loaded(&mut memory);
        image.filter_host_literals = true;

        assert_eq!(image.find(anchor), [image.base + 0x2500]);
        assert!(image.index.literal_filter.lock().unwrap().is_some());
        assert_eq!(image.find(old), [image.base + start]);
        assert_eq!(image.find(&[0x81, 0xff, 0xff]), [image.base + edge + 0x81]);
        super::with_literal_write(image.base + edge, new.len() - 4, || {
            memory[edge..start + old.len()].copy_from_slice(&new[4..]);
        });
        assert!(image.find(old).is_empty());
        assert_eq!(image.find(new), [image.base + start]);

        image.release_tables();
        assert!(image.index.literal_filter.lock().unwrap().is_none());
        assert_eq!(image.find(new), [image.base + start]);
        assert!(image.index.literal_filter.lock().unwrap().is_none());
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn vectorized_literal_grams_match_scalar_across_load_boundaries() {
        use super::{LITERAL_FILTER_WORDS, LiteralFilter};
        let bytes: Vec<_> = (0..=u8::MAX).flat_map(|byte| [byte, b'A', b'b', b'!']).collect();
        for len in 0..=bytes.len() {
            let mut vector = [0; LITERAL_FILTER_WORDS];
            LiteralFilter::fill_grams(&bytes[..len], &mut vector);

            let mut scalar = [0; LITERAL_FILTER_WORDS];
            for key in bytes[..len].windows(3).filter_map(LiteralFilter::gram) {
                scalar[key / 64] |= 1u64 << (key % 64);
            }
            assert_eq!(vector, scalar, "gram map for a {len}-byte slice");
        }
    }

    const LEA: [u8; 3] = [0x48, 0x8D, 0x05];

    #[test]
    fn byte_store_cache_excludes_raw_matches_and_revalidates_the_instruction() {
        let offset = 0x2c0usize;
        let operand = (offset as u32).to_le_bytes();
        let make_image = |store: usize| {
            let mut memory = amd64_image(0x2100);
            memory[0x1100..0x1104].copy_from_slice(&operand);
            memory[0x1140..0x1143].copy_from_slice(&[0x88, 0x8c, 0x24]);
            memory[0x1143..0x1147].copy_from_slice(&operand);
            memory[store..store + 2].copy_from_slice(&[0x88, 0x88]);
            memory[store + 2..store + 6].copy_from_slice(&operand);
            memory
        };
        let mut first = make_image(0x1180);
        let image = loaded(&mut first);
        assert_eq!(image.byte_store_offsets(offset), Some(vec![image.base + 0x1182]));
        let saved = image.snapshot().unwrap();

        let mut moved = make_image(0x1200);
        moved[0x1180..0x1182].copy_from_slice(&[0x8a, 0x88]);
        moved[0x1182..0x1186].copy_from_slice(&operand);
        let image = loaded(&mut moved);
        assert_eq!(image.restore(&saved), Ok(1));
        assert_eq!(image.byte_store_offsets(offset), Some(vec![image.base + 0x1202]));
    }

    #[test]
    fn literal_slices_check_both_the_pointer_and_length_when_reusing_saved_answers() {
        let fixture = |first: usize, second: usize| {
            let mut bytes = amd64_image(0x2100);
            bytes[0x2210..0x2218].copy_from_slice(&first.to_le_bytes());
            bytes[0x2500..0x250b].copy_from_slice(b"anchor-long");
            let other = bytes.as_ptr() as usize + 0x2500;
            bytes[0x2250..0x2258].copy_from_slice(&other.to_le_bytes());
            bytes[0x2258..0x2260].copy_from_slice(&second.to_le_bytes());
            bytes
        };
        let mut first = fixture(6, 11);
        let image = loaded(&mut first);
        assert_eq!(image.literal_slice_refs(b"anchor"), [image.base + 0x2208]);
        let saved = image.snapshot().unwrap();

        let mut changed = fixture(7, 6);
        let image = loaded(&mut changed);
        assert_eq!(image.restore(&saved), Ok(1));
        assert_eq!(image.literal_slice_refs(b"anchor"), [image.base + 0x2250]);
    }

    #[test]
    fn saved_answers_are_reused_only_while_the_bytes_still_agree() {
        let mut first = amd64_image(0x2100);
        let image = loaded(&mut first);
        assert!(image.build().unwrap().ends_with("-60000001-00003000-00000000"));
        assert_eq!(image.find(b"anchor"), [image.base + 0x2100]);
        assert_eq!(image.lea_refs(image.base + 0x2100), [image.base + 0x1040]);
        assert_eq!(image.pointer_refs(image.base + 0x2100), [image.base + 0x2208]);
        assert_eq!(image.find_code(&LEA), Some(vec![image.base + 0x1040]));
        let saved = image.snapshot().unwrap();
        assert_eq!(image.snapshot(), None);

        let mut same = amd64_image(0x2100);
        same[0x2500..0x2506].copy_from_slice(b"anchor");
        same[0x1080..0x1083].copy_from_slice(&LEA);
        let image = loaded(&mut same);
        assert_eq!(image.restore(&saved), Ok(4));
        assert_eq!(image.find(b"anchor"), [image.base + 0x2100]);
        assert_eq!(image.lea_refs(image.base + 0x2100), [image.base + 0x1040]);
        assert_eq!(image.pointer_refs(image.base + 0x2100), [image.base + 0x2208]);
        assert_eq!(image.find_code(&LEA), Some(vec![image.base + 0x1040]));
        assert_eq!(image.snapshot(), None);

        let mut moved = amd64_image(0x2300);
        let image = loaded(&mut moved);
        assert_eq!(image.restore(&saved), Ok(4));
        assert_eq!(image.find(b"anchor"), [image.base + 0x2300]);
        assert!(image.lea_refs(image.base + 0x2100).is_empty());
        assert_eq!(image.lea_refs(image.base + 0x2300), [image.base + 0x1040]);
        assert!(image.snapshot().is_some());
    }

    #[test]
    fn saved_answers_round_trip_past_four_thousand_entries() {
        let mut memory = amd64_image(0x2100);
        let image = loaded(&mut memory);
        for i in 0..=4096u32 {
            image.remember(super::Query::Find(i.to_le_bytes().to_vec()), &[]);
        }
        let saved = image.snapshot().unwrap();
        assert_eq!(image.restore(&saved), Ok(4097));
    }

    #[test]
    fn pointer_and_byte_queries_keep_distinct_saved_answers() {
        let fixture = || {
            let mut memory = amd64_image(0x2100);
            let base = memory.as_ptr() as usize;
            memory[0x1100..0x1108].copy_from_slice(&(base + 0x2100).to_le_bytes());
            memory[0x2221..0x2229].copy_from_slice(&(base + 0x2100).to_le_bytes());
            memory
        };
        let mut original = fixture();
        let image = loaded(&mut original);
        let target = image.base + 0x2100;
        assert_eq!(image.pointer_refs(target), [image.base + 0x2208]);
        assert_eq!(
            image.find(&target.to_le_bytes()),
            [image.base + 0x2208, image.base + 0x2221]
        );
        let saved = image.snapshot().unwrap();
        assert!(image.index.pointer_slots.lock().unwrap().is_some());
        image.release_tables();
        assert_eq!(image.pointer_refs(target), [image.base + 0x2208]);
        assert!(image.index.pointer_slots.lock().unwrap().is_none());

        let mut rebased = fixture();
        let image = loaded(&mut rebased);
        let target = image.base + 0x2100;
        assert_eq!(image.restore(&saved), Ok(2));
        assert_eq!(
            image.find(&target.to_le_bytes()),
            [image.base + 0x2208, image.base + 0x2221]
        );
        assert_eq!(image.pointer_refs(target), [image.base + 0x2208]);
        assert_eq!(image.snapshot(), None);
        assert!(image.index.pointer_slots.lock().unwrap().is_none());
    }

    #[test]
    fn answers_nobody_asked_for_again_are_not_saved_again() {
        let mut first = amd64_image(0x2100);
        let image = loaded(&mut first);
        image.find(b"anchor");
        image.lea_refs(image.base + 0x2100);
        let saved = image.snapshot().unwrap();

        let mut second = amd64_image(0x2100);
        let image = loaded(&mut second);
        assert_eq!(image.restore(&saved), Ok(2));
        image.find(b"anchor");
        assert!(image.find(b"missing").is_empty());
        let saved = image.snapshot().unwrap();

        let mut third = amd64_image(0x2100);
        let image = loaded(&mut third);
        assert_eq!(image.restore(&saved), Ok(2));
        assert_eq!(image.find(b"anchor"), [image.base + 0x2100]);
        assert!(image.find(b"missing").is_empty());
        assert_eq!(image.snapshot(), None);
    }

    #[test]
    fn an_answer_the_last_save_left_out_is_saved_once_it_is_used() {
        let mut first = amd64_image(0x2100);
        let image = loaded(&mut first);
        image.find(b"anchor");
        image.lea_refs(image.base + 0x2100);
        let saved = image.snapshot().unwrap();

        let mut second = amd64_image(0x2100);
        let image = loaded(&mut second);
        assert_eq!(image.restore(&saved), Ok(2));
        image.find(b"anchor");
        image.find(b"missing");
        let without_the_reference = image.snapshot().unwrap();
        assert_eq!(image.snapshot(), None);
        assert_eq!(image.lea_refs(image.base + 0x2100), [image.base + 0x1040]);
        let with_the_reference = image.snapshot().unwrap();
        assert_eq!(image.snapshot(), None);
        image.unsaved();
        assert_eq!(image.snapshot(), Some(with_the_reference.clone()));

        let mut third = amd64_image(0x2100);
        let image = loaded(&mut third);
        assert_eq!(image.restore(&without_the_reference), Ok(2));
        assert_eq!(image.restore(&with_the_reference), Ok(3));
    }

    #[test]
    fn malformed_saved_answers_are_refused_whole() {
        let mut memory = amd64_image(0x2100);
        let image = loaded(&mut memory);
        image.find(b"anchor");
        let saved = image.snapshot().unwrap();
        let mut fresh = amd64_image(0x2100);
        let image = loaded(&mut fresh);
        let wrong_magic = [&b"EQLA\x02"[..], &saved[5..]].concat();
        let unknown_kind = [&saved[..5], &[9u8][..]].concat();
        let huge_count = [&saved[..5], &[1u8, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff][..]].concat();
        let repeated_hit = [
            &saved[..5],
            &[1u8, 0, 0x21, 0, 0, 2, 0, 0, 0, 0x40, 0x10, 0, 0, 0x40, 0x10, 0, 0][..],
        ]
        .concat();
        let outside_literals = [
            &saved[..5],
            &[0u8, 2, 0, 0, 0, b'P', b'E', 1, 0, 0, 0, 0x80, 0, 0, 0][..],
        ]
        .concat();
        for bad in [
            &saved[..saved.len() - 1],
            &wrong_magic[..],
            &unknown_kind[..],
            &huge_count[..],
            &b""[..],
        ] {
            assert_eq!(image.restore(bad), Err(super::MalformedAnswers));
        }
        assert_eq!(image.restore(&repeated_hit), Err(super::MalformedAnswers));
        assert_eq!(image.find(b"anchor"), [image.base + 0x2100]);
        assert_eq!(image.restore(&outside_literals), Ok(1));
        assert!(image.find(b"PE").is_empty());
        assert_eq!(image.restore(&saved), Ok(1));
    }

    fn put_location(memory: &mut [u8], at: usize) {
        let base = memory.as_ptr() as usize;
        memory[0x2400..0x2408].copy_from_slice(b"src/x.rs");
        memory[at..at + 8].copy_from_slice(&(base + 0x2400).to_le_bytes());
        memory[at + 8..at + 16].copy_from_slice(&8usize.to_le_bytes());
        memory[at + 16..at + 20].copy_from_slice(&3u32.to_le_bytes());
        memory[at + 20..at + 24].copy_from_slice(&7u32.to_le_bytes());
    }

    #[test]
    fn saved_column_answers_are_reused_only_while_the_location_is_still_there() {
        let mut first = amd64_image(0x2100);
        put_location(&mut first, 0x2600);
        let image = loaded(&mut first);
        assert_eq!(image.locations_at_column(b"x.rs", 7), [image.base + 0x2600]);
        assert!(image.locations_at_column(b"x.rs", 8).is_empty());
        let saved = image.snapshot().unwrap();

        let mut same = amd64_image(0x2100);
        put_location(&mut same, 0x2600);
        let image = loaded(&mut same);
        assert_eq!(image.restore(&saved), Ok(2));
        assert_eq!(image.locations_at_column(b"x.rs", 7), [image.base + 0x2600]);
        assert!(image.locations_at_column(b"x.rs", 8).is_empty());
        assert_eq!(image.snapshot(), None);

        let mut moved = amd64_image(0x2100);
        put_location(&mut moved, 0x2640);
        let image = loaded(&mut moved);
        assert_eq!(image.restore(&saved), Ok(2));
        assert_eq!(image.locations_at_column(b"x.rs", 7), [image.base + 0x2640]);
        assert!(image.snapshot().is_some());
    }

    #[test]
    fn indexes_read_only_columns_and_scans_writable_records_live() {
        let mut memory = amd64_image(0x2100);
        memory.resize(0x4000, 0);
        memory[0x86..0x88].copy_from_slice(&3u16.to_le_bytes());
        memory[0xd0..0xd4].copy_from_slice(&0x4000u32.to_le_bytes());
        memory[0x1d8..0x1e0].copy_from_slice(b".data\0\0\0");
        memory[0x1e0..0x1e4].copy_from_slice(&0x1000u32.to_le_bytes());
        memory[0x1e4..0x1e8].copy_from_slice(&0x3000u32.to_le_bytes());
        memory[0x1fc..0x200].copy_from_slice(&0xc000_0040u32.to_le_bytes());

        put_location(&mut memory, 0x2600);
        put_location(&mut memory, 0x2640);
        memory[0x2654..0x2658].copy_from_slice(&0u32.to_le_bytes());
        put_location(&mut memory, 0x3600);
        let image = loaded(&mut memory);

        assert_eq!(
            image.locations_at_column(b"src\\x.rs", 7),
            [image.base + 0x2600, image.base + 0x3600]
        );
        assert_eq!(image.locations_at_column(b"x.rs", 0), [image.base + 0x2640]);
        assert!(image.index.location_columns.lock().unwrap().is_some());

        memory[0x3614..0x3618].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(image.locations_at_column(b"x.rs", 9), [image.base + 0x3600]);
        assert_eq!(image.locations_at_column(b"x.rs", 7), [image.base + 0x2600]);
        let path = image.read_uint(image.base + 0x2600, 8).unwrap();
        assert_eq!(
            image.pointer_refs(path),
            [image.base + 0x2600, image.base + 0x2640, image.base + 0x3600]
        );
        assert_eq!(
            image.locations_in_file(b"src/x.rs"),
            [image.base + 0x2600, image.base + 0x3600]
        );
        let replacement = image.base + 0x3680;
        memory[0x3680..0x3688].copy_from_slice(b"alt/x.rs");
        memory[0x3600..0x3608].copy_from_slice(&replacement.to_le_bytes());
        assert_eq!(image.pointer_refs(replacement), [image.base + 0x3600]);
        assert_eq!(image.pointer_refs(path), [image.base + 0x2600, image.base + 0x2640]);
        assert_eq!(image.locations_in_file(b"alt/x.rs"), [image.base + 0x3600]);
        assert_eq!(image.locations_in_file(b"src/x.rs"), [image.base + 0x2600]);
        image.release_tables();
        assert!(image.index.location_columns.lock().unwrap().is_none());
        assert!(image.index.pointer_slots.lock().unwrap().is_none());
        assert_eq!(image.locations_at_column(b"x.rs", 0), [image.base + 0x2640]);
        assert!(image.index.location_columns.lock().unwrap().is_none());
    }

    #[test]
    fn finds_the_locations_of_a_file_at_every_column() {
        let mut memory = amd64_image(0x2100);
        put_location(&mut memory, 0x2600);
        put_location(&mut memory, 0x2640);
        memory[0x2654..0x2658].copy_from_slice(&9u32.to_le_bytes());
        put_location(&mut memory, 0x2680);
        memory[0x2694..0x2698].copy_from_slice(&0u32.to_le_bytes());
        put_location(&mut memory, 0x26c0);
        memory[0x2480..0x2488].copy_from_slice(b"alt\\x.rs");
        let other_path = memory.as_ptr() as usize + 0x2480;
        memory[0x26c0..0x26c8].copy_from_slice(&other_path.to_le_bytes());
        let image = loaded(&mut memory);
        let both = [image.base + 0x2600, image.base + 0x2640];
        assert_eq!(
            image.locations_in_file(b"x.rs"),
            [image.base + 0x2600, image.base + 0x2640, image.base + 0x26c0]
        );
        assert_eq!(image.locations_in_file(b"src\\x.rs"), both);
        assert!(image.locations_in_file(b"c/x.rs").is_empty());
        assert!(image.locations_in_file(b"y.rs").is_empty());
        let saved = image.snapshot().unwrap();

        let mut moved = amd64_image(0x2100);
        put_location(&mut moved, 0x2600);
        let image = loaded(&mut moved);
        assert_eq!(image.restore(&saved), Ok(4));
        assert_eq!(image.locations_in_file(b"x.rs"), [image.base + 0x2600]);
    }

    fn elf_image(notes: u16) -> Vec<u8> {
        let mut memory = vec![0u8; 0x1000];
        let mut put = |at: usize, bytes: &[u8]| memory[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, b"\x7fELF");
        put(0x12, &0x3eu16.to_le_bytes());
        put(0x20, &0x40u64.to_le_bytes());
        put(0x36, &0x38u16.to_le_bytes());
        put(0x38, &(1 + notes).to_le_bytes());
        put(0x40, &1u32.to_le_bytes());
        put(0x44, &4u32.to_le_bytes());
        put(0x68, &0x1000u64.to_le_bytes());
        put(0x78, &4u32.to_le_bytes());
        put(0x88, &0x100u64.to_le_bytes());
        put(0x98, &24u64.to_le_bytes());
        put(0x100, &[4, 0, 0, 0, 8, 0, 0, 0, 3, 0, 0, 0]);
        put(0x10c, b"GNU\0");
        put(0x110, &[1, 2, 3, 4, 5, 6, 7, 8]);
        put(0x800, b"anchor");
        memory
    }

    #[test]
    fn elf_images_save_answers_under_their_gnu_build_id() {
        let memory = elf_image(1);
        let image = super::Image::loaded(memory.as_ptr() as usize, memory.len());
        assert_eq!(image.elf_build_id(), Ok(&[1, 2, 3, 4, 5, 6, 7, 8][..]));
        assert!(image.build().unwrap().ends_with("-04030201-08070605-00000000"));
        assert_eq!(image.find(b"anchor"), [image.base + 0x800]);
        assert!(image.snapshot().is_some());
    }

    #[test]
    fn an_elf_image_without_a_build_id_says_why_it_saves_nothing() {
        let memory = elf_image(0);
        let image = super::Image::loaded(memory.as_ptr() as usize, memory.len());
        let uncached = image.build().unwrap_err();
        assert_eq!(uncached, super::Uncached::Elf(super::BuildIdError::NoBuildId));
        assert_eq!(
            uncached.to_string(),
            "the ELF image has no build id, it has no GNU build-id note"
        );
        assert_eq!(image.find(b"anchor"), [image.base + 0x800]);
        assert_eq!(image.snapshot(), None);
    }

    #[test]
    fn arm64_pe_bounds_use_packed_lengths_and_unwind_records() {
        let mut memory = amd64_image(0x2100);
        memory[0x84..0x86].copy_from_slice(&0xaa64u16.to_le_bytes());
        for (at, value) in [
            (0x120, 0x2200u32),
            (0x124, 16),
            (0x2200, 0x1000),
            (0x2204, 0x41),
            (0x2208, 0x1100),
            (0x220c, 0x2300),
            (0x2300, 0x8000_0008),
        ] {
            memory[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let base = memory.as_ptr() as usize;
        let image = super::Image::loaded(base, memory.len());
        assert!(image.arm64);
        assert_eq!(
            image.function_bounds(base + 0x103c),
            Some((base + 0x1000, base + 0x1040))
        );
        assert_eq!(image.function_bounds(base + 0x1040), None);
        assert_eq!(
            image.function_bounds(base + 0x1104),
            Some((base + 0x1100, base + 0x1120))
        );
    }

    #[test]
    fn i386_pe_images_are_refused_a_build_and_save_nothing() {
        let mut memory = amd64_image(0x2100);
        memory[..2].copy_from_slice(b"MZ");
        memory[0x84..0x86].copy_from_slice(&0x014cu16.to_le_bytes());
        let image = loaded(&mut memory);
        let uncached = image.build().unwrap_err();
        assert_eq!(uncached, super::Uncached::PeMachine(0x014c));
        assert_eq!(uncached.to_string(), "PE machine 0x014c is neither x86-64 nor arm64");
        assert_eq!(image.find(b"anchor"), [image.base + 0x2100]);
        assert_eq!(image.snapshot(), None);
        assert_eq!(
            crate::utils::pins::identity(&image).map(|identity| identity.build),
            Err(crate::utils::pins::IdentityError::NoPeBuild)
        );
    }

    #[test]
    fn every_platform_image_saves_its_answers() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = load(variable) else {
                continue;
            };
            assert!(image.build().is_ok(), "{variable} has no build to save answers under");
            assert!(!image.find(b"typing.rs").is_empty());
            assert!(image.snapshot().is_some(), "{variable} did not keep its answer");
        }
    }

    fn put_indirect(memory: &mut [u8], at: usize, opcode: u8) {
        let rel = (0x2208 - (at as i32 + 6)).to_le_bytes();
        memory[at..at + 2].copy_from_slice(&[0xFF, opcode]);
        memory[at + 2..at + 6].copy_from_slice(&rel);
    }

    #[test]
    fn indirect_calls_are_indexed_and_saved_while_the_bytes_still_agree() {
        let mut first = amd64_image(0x2100);
        put_indirect(&mut first, 0x1100, 0x15);
        put_indirect(&mut first, 0x1200, 0x25);
        let image = loaded(&mut first);
        let (slot, target) = (image.base + 0x2208, image.base + 0x2100);
        assert_eq!(
            image.refs(super::Reference::Indirect, slot),
            [image.base + 0x1100, image.base + 0x1200]
        );
        assert_eq!(image.callers(target), [image.base + 0x1100]);
        let saved = image.snapshot().unwrap();

        let mut same = amd64_image(0x2100);
        put_indirect(&mut same, 0x1100, 0x15);
        put_indirect(&mut same, 0x1200, 0x25);
        let image = loaded(&mut same);
        assert_eq!(image.restore(&saved), Ok(3));
        assert_eq!(image.callers(image.base + 0x2100), [image.base + 0x1100]);
        assert!(image.index.indirect.lock().unwrap().is_none());
        assert_eq!(image.snapshot(), None);

        let mut moved = amd64_image(0x2100);
        put_indirect(&mut moved, 0x1180, 0x15);
        let image = loaded(&mut moved);
        assert_eq!(image.restore(&saved), Ok(3));
        assert_eq!(image.callers(image.base + 0x2100), [image.base + 0x1180]);
        assert!(image.snapshot().is_some());
    }

    fn put_call(memory: &mut [u8], at: usize) {
        let rel = (0x2100 - (at as i32 + 5)).to_le_bytes();
        memory[at] = 0xE8;
        memory[at + 1..at + 5].copy_from_slice(&rel);
    }

    #[test]
    fn too_many_direct_calls_are_saved_as_a_proof_the_next_launch_trusts_without_a_table() {
        use super::Bounded;
        let mut first = amd64_image(0x2100);
        for at in [0x1100, 0x1200, 0x1300] {
            put_call(&mut first, at);
        }
        let image = loaded(&mut first);
        let target = image.base + 0x2100;
        let at = |offsets: &[usize]| offsets.iter().map(|&offset| image.base + offset).collect::<Vec<_>>();
        assert_eq!(
            image.call_refs_within(target, 3),
            Bounded::Within(at(&[0x1100, 0x1200, 0x1300]))
        );
        assert_eq!(image.call_refs_within(target, 2), Bounded::Over);
        let saved = image.snapshot().unwrap();

        let mut same = amd64_image(0x2100);
        for at in [0x1100, 0x1200, 0x1300] {
            put_call(&mut same, at);
        }
        let image = loaded(&mut same);
        assert_eq!(image.restore(&saved), Ok(2));
        assert_eq!(image.call_refs_within(image.base + 0x2100, 2), Bounded::Over);
        assert!(image.index.calls.lock().unwrap().is_none());

        let mut fewer = amd64_image(0x2100);
        for at in [0x1100, 0x1200] {
            put_call(&mut fewer, at);
        }
        let image = loaded(&mut fewer);
        assert_eq!(image.restore(&saved), Ok(2));
        assert_eq!(
            image.call_refs_within(image.base + 0x2100, 2),
            Bounded::Within(vec![image.base + 0x1100, image.base + 0x1200])
        );
    }

    #[test]
    fn a_proof_the_bytes_no_longer_hold_is_dropped_and_not_saved_again() {
        use super::{Bounded, Query};
        let mut first = amd64_image(0x2100);
        for at in [0x1100, 0x1200, 0x1300] {
            put_call(&mut first, at);
        }
        let image = loaded(&mut first);
        assert_eq!(image.call_refs_within(image.base + 0x2100, 2), Bounded::Over);
        let saved = image.snapshot().unwrap();

        let mut fewer = amd64_image(0x2100);
        for at in [0x1100, 0x1200] {
            put_call(&mut fewer, at);
        }
        let image = loaded(&mut fewer);
        image.restore(&saved).unwrap();
        assert!(matches!(
            image.call_refs_within(image.base + 0x2100, 2),
            Bounded::Within(_)
        ));
        assert!(
            !image
                .index
                .answers
                .lock()
                .unwrap()
                .known
                .contains_key(&Query::CallsOver(0x2100, 2))
        );
        let resaved = image.snapshot().unwrap();
        let image = loaded(&mut fewer);
        image.restore(&resaved).unwrap();
        assert!(
            !image
                .index
                .answers
                .lock()
                .unwrap()
                .known
                .contains_key(&Query::CallsOver(0x2100, 2))
        );
    }

    #[test]
    fn an_image_without_a_code_range_saves_no_proof() {
        use super::Bounded;
        let mut memory = amd64_image(0x2100);
        memory[0x9c..0xa0].copy_from_slice(&0x10_0000u32.to_le_bytes());
        for at in [0x1100, 0x1200, 0x1300] {
            put_call(&mut memory, at);
        }
        let image = loaded(&mut memory);
        assert!(image.code.is_none() && image.build().is_ok());
        assert_eq!(image.call_refs_within(image.base + 0x2100, 2), Bounded::Over);
        assert!(image.index.answers.lock().unwrap().known.is_empty());
    }

    #[test]
    fn a_query_past_its_limit_keeps_only_the_proof_and_not_every_site() {
        use super::{Bounded, Query};
        let mut memory = amd64_image(0x2100);
        for at in [0x1100, 0x1200, 0x1300] {
            put_call(&mut memory, at);
        }
        let image = loaded(&mut memory);
        assert_eq!(image.call_refs_within(image.base + 0x2100, 1), Bounded::Over);
        let answers = image.index.answers.lock().unwrap();
        assert!(!answers.known.contains_key(&Query::Call(0x2100)));
        assert_eq!(answers.known[&Query::CallsOver(0x2100, 1)].hits, [0x1100, 0x1200]);
    }

    #[test]
    fn a_large_direct_proof_prefers_fewer_code_pages() {
        use super::{Bounded, Image, Query};
        let mut memory = amd64_image(0x2100);
        memory.resize(0x7000, 0);
        memory[0x9c..0xa0].copy_from_slice(&0x4000u32.to_le_bytes());
        memory[0xd0..0xd4].copy_from_slice(&0x7000u32.to_le_bytes());
        memory[0x190..0x194].copy_from_slice(&0x4000u32.to_le_bytes());
        memory[0x1bc..0x1c0].copy_from_slice(&0x5000u32.to_le_bytes());
        for site in [0x1100, 0x2200, 0x3100, 0x3140, 0x3180] {
            put_call(&mut memory, site);
        }

        let image = Image::loaded(memory.as_ptr() as usize, memory.len());
        let target = image.base + 0x2100;
        assert_eq!(image.call_refs_within(target, 2), Bounded::Over);
        assert_eq!(image.callers_within(target, 2), Bounded::Over);
        let answers = image.index.answers.lock().unwrap();
        assert_eq!(
            answers.known[&Query::CallsOver(0x2100, 2)].hits,
            [0x3100, 0x3140, 0x3180]
        );
        assert_eq!(
            answers.known[&Query::CallersOver(0x2100, 2)].hits,
            [0x3100, 0x3140, 0x3180]
        );
        assert!(!answers.known.contains_key(&Query::Call(0x2100)));
        assert!(answers.known.contains_key(&Query::PointerSlot(0x2100)));
        drop(answers);
        let saved = image.snapshot().unwrap();
        drop(image);

        let image = Image::loaded(memory.as_ptr() as usize, memory.len());
        assert_eq!(image.restore(&saved), Ok(3));
        assert_eq!(image.call_refs_within(target, 2), Bounded::Over);
        assert_eq!(image.callers_within(target, 2), Bounded::Over);
        assert!(image.index.calls.lock().unwrap().is_none());
        assert!(image.index.indirect.lock().unwrap().is_none());
    }

    #[test]
    fn calls_through_a_slot_count_toward_the_bound_and_prove_it_alone() {
        use super::Bounded;
        let mut first = amd64_image(0x2100);
        put_indirect(&mut first, 0x1100, 0x15);
        put_call(&mut first, 0x1200);
        let image = loaded(&mut first);
        assert_eq!(image.callers_within(image.base + 0x2100, 1), Bounded::Over);
        assert_eq!(image.only_caller(image.base + 0x2100), None);
        let saved = image.snapshot().unwrap();
        let mut again = amd64_image(0x2100);
        let image = loaded(&mut again);
        image.restore(&saved).unwrap();
        assert_eq!(
            image.index.answers.lock().unwrap().known[&super::Query::CallersOver(0x2100, 1)].hits,
            [0x1100, 0x1200]
        );

        let proof_only = [
            &b"EQLA\x01"[..],
            &[8],
            &0x2100u32.to_le_bytes(),
            &1u32.to_le_bytes(),
            &2u32.to_le_bytes(),
            &0x1100u32.to_le_bytes(),
            &0x1200u32.to_le_bytes(),
        ]
        .concat();
        let mut same = amd64_image(0x2100);
        put_indirect(&mut same, 0x1100, 0x15);
        put_call(&mut same, 0x1200);
        let image = loaded(&mut same);
        assert_eq!(image.restore(&proof_only), Ok(1));
        assert_eq!(image.callers_within(image.base + 0x2100, 1), Bounded::Over);
        assert!(image.index.calls.lock().unwrap().is_none());
        assert!(image.index.indirect.lock().unwrap().is_none());

        let mut jumps = amd64_image(0x2100);
        put_indirect(&mut jumps, 0x1100, 0x25);
        put_call(&mut jumps, 0x1200);
        let image = loaded(&mut jumps);
        assert_eq!(image.restore(&proof_only), Ok(1));
        assert_eq!(image.only_caller(image.base + 0x2100), Some(image.base + 0x1200));
    }

    #[test]
    fn a_bounded_caller_query_lists_the_sites_in_the_order_of_the_full_one() {
        use super::Bounded;
        let mut bytes = amd64_image(0x2100);
        put_indirect(&mut bytes, 0x1300, 0x15);
        put_indirect(&mut bytes, 0x1100, 0x15);
        put_call(&mut bytes, 0x1200);
        let image = loaded(&mut bytes);
        let sites = vec![image.base + 0x1200, image.base + 0x1100, image.base + 0x1300];
        assert_eq!(image.callers(image.base + 0x2100), sites);
        assert_eq!(image.callers_within(image.base + 0x2100, 3), Bounded::Within(sites));
    }

    #[test]
    fn slot_branches_are_found_up_to_the_last_offset_of_the_code() {
        let mut memory = amd64_image(0x2100);
        put_indirect(&mut memory, 0x1100, 0x15);
        put_indirect(&mut memory, 0x1200, 0x25);
        put_indirect(&mut memory, 0x1ffa, 0x15);
        memory[0x1300..0x1302].copy_from_slice(&[0xFF, 0x15]);
        memory[0x1302..0x1306].copy_from_slice(&(0x2300 - 0x1306i32).to_le_bytes());
        let image = loaded(&mut memory);
        let target = image.base + 0x2100;
        let at = |offsets: &[usize]| offsets.iter().map(|&offset| image.base + offset).collect::<Vec<_>>();
        assert_eq!(
            image.through_slots(target, super::Branch::CallOrJump),
            at(&[0x1100, 0x1200, 0x1ffa])
        );
        assert_eq!(image.through_slots(target, super::Branch::Call), at(&[0x1100, 0x1ffa]));
        assert_eq!(image.callers(target), at(&[0x1100, 0x1ffa]));
    }

    #[test]
    fn slot_branches_match_a_full_pass_over_the_code() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF"] {
            let Some((_memory, image)) = load(variable) else {
                continue;
            };
            let &(sibling, _) = image
                .functions_at_column(b"build_expiry.rs", 49)
                .first()
                .unwrap_or_else(|| panic!("{variable}: no function at build_expiry.rs column 49"));
            let slots = image.pointer_refs(sibling);
            let code = image.code().unwrap_or_else(|| panic!("{variable}: no code section"));
            let bytes = code
                .read(code.base, code.size)
                .unwrap_or_else(|| panic!("{variable}: code section unreadable"));
            let full_pass: Vec<usize> = bytes
                .windows(6)
                .enumerate()
                .filter(|(_, window)| window[0] == 0xFF && matches!(window[1], 0x15 | 0x25))
                .filter(|&(at, window)| {
                    let rel = i32::from_le_bytes([window[2], window[3], window[4], window[5]]);
                    slots.contains(&(code.base + at + 6).wrapping_add(rel as usize))
                })
                .map(|(at, _)| code.base + at)
                .collect();
            assert_eq!(
                image.through_slots(sibling, super::Branch::CallOrJump),
                full_pass,
                "{variable}"
            );
        }
    }

    fn put_rel32(memory: &mut [u8], at: usize, opcode: &[u8], target: usize) {
        let next = at + opcode.len() + 4;
        memory[at..at + opcode.len()].copy_from_slice(opcode);
        memory[at + opcode.len()..next].copy_from_slice(&(target as i32 - next as i32).to_le_bytes());
    }

    fn amd64_callees_image() -> Vec<u8> {
        let mut memory = amd64_image(0x2100);
        memory[0x120..0x124].copy_from_slice(&0x2800u32.to_le_bytes());
        memory[0x124..0x128].copy_from_slice(&36u32.to_le_bytes());
        for (i, (begin, end)) in [(0x1100u32, 0x111eu32), (0x1180, 0x11a0), (0x1200, 0x1210)]
            .into_iter()
            .enumerate()
        {
            memory[0x2800 + i * 12..0x2804 + i * 12].copy_from_slice(&begin.to_le_bytes());
            memory[0x2804 + i * 12..0x2808 + i * 12].copy_from_slice(&end.to_le_bytes());
        }
        put_rel32(&mut memory, 0x1100, &[0xE8], 0x1200);
        put_rel32(&mut memory, 0x1105, &[0xFF, 0x15], 0x2210);
        put_rel32(&mut memory, 0x110b, &[0xE8], 0x1100);
        memory[0x1110..0x1112].copy_from_slice(&[0xEB, 0x6E]);
        put_rel32(&mut memory, 0x1112, &[0xFF, 0x25], 0x2218);
        memory[0x1118] = 0xC3;
        put_rel32(&mut memory, 0x1119, &[0xE9], 0x1500);
        put_rel32(&mut memory, 0x1200, &[0xE8], 0x1600);
        put_rel32(&mut memory, 0x1800, &[0xE8], 0x1200);
        memory[0x1805] = 0xC3;
        put_rel32(&mut memory, 0x1806, &[0xE8], 0x1300);
        put_rel32(&mut memory, 0x1840, &[0xFF, 0x15], 0x2220);
        put_rel32(&mut memory, 0x1846, &[0xFF, 0x15], 0x2228);
        put_rel32(&mut memory, 0x184c, &[0xFF, 0x15], 0x2210);
        memory
    }

    fn amd64_callees_loaded(memory: &mut [u8]) -> super::Image {
        let base = memory.as_ptr() as usize;
        memory[0x2210..0x2218].copy_from_slice(&(base + 0x1300).to_le_bytes());
        memory[0x2218..0x2220].copy_from_slice(&(base + 0x1400).to_le_bytes());
        memory[0x2220..0x2228].copy_from_slice(&(base + 0x2100).to_le_bytes());
        memory[0x2228..0x2230].copy_from_slice(&0x1234u64.to_le_bytes());
        loaded(memory)
    }

    #[test]
    fn x86_callees_count_the_branch_kinds_each_rule_asks_for() {
        use super::{Arm64Rule, Arm64Thunks, Callees, Follow, Own, Reach, Slots, X86Jumps, X86Rule};
        let mut memory = amd64_callees_image();
        let image = amd64_callees_loaded(&mut memory);
        let at = |pairs: &[(usize, usize)]| -> Vec<(usize, usize)> {
            pairs
                .iter()
                .map(|&(site, to)| (image.base + site, image.base + to))
                .collect()
        };
        let (start, end) = (image.base + 0x1100, image.base + 0x111e);
        assert_eq!(image.function_bounds(image.base + 0x1105), Some((start, end)));
        assert_eq!(
            image.branches(start, end, Callees::DIRECT),
            at(&[(0x1100, 0x1200), (0x110b, 0x1100), (0x1119, 0x1500)])
        );
        assert_eq!(image.calls_in(start, end), image.branches(start, end, Callees::DIRECT));
        assert_eq!(
            image.branches(start, end, Callees::CALLS),
            at(&[(0x1100, 0x1200), (0x1105, 0x1300), (0x110b, 0x1100)])
        );
        let every_branch_outside = Callees {
            x86: X86Rule {
                jumps: X86Jumps::Any,
                ..Callees::CALLS.x86
            },
            own: Own::Dropped(Follow::Nothing),
            ..Callees::CALLS
        };
        assert_eq!(
            image.branches(start, end, every_branch_outside),
            at(&[
                (0x1100, 0x1200),
                (0x1105, 0x1300),
                (0x1110, 0x1180),
                (0x1112, 0x1400),
                (0x1119, 0x1500)
            ])
        );
        let until_return = Callees {
            reach: Reach::FirstReturn,
            ..Callees::DIRECT
        };
        assert_eq!(
            image.branches(start, end, until_return),
            at(&[(0x1100, 0x1200), (0x110b, 0x1100)])
        );
        let (call_ret_call, after) = (image.base + 0x1800, image.base + 0x180b);
        assert_eq!(
            image.branches(call_ret_call, after, until_return),
            at(&[(0x1800, 0x1200)])
        );
        assert_eq!(
            image.branches(call_ret_call, after, Callees::DIRECT),
            at(&[(0x1800, 0x1200), (0x1806, 0x1300)])
        );
        let slot_calls = |slots: Slots| {
            let rule = Callees {
                x86: X86Rule {
                    slots,
                    ..Callees::CALLS.x86
                },
                ..Callees::CALLS
            };
            image.branches(image.base + 0x1840, image.base + 0x1852, rule)
        };
        assert_eq!(
            slot_calls(Slots::InImage),
            at(&[(0x1840, 0x2100), (0x1846, 0x1234), (0x184c, 0x1300)])
        );
        assert_eq!(slot_calls(Slots::InCode), at(&[(0x184c, 0x1300)]));
        assert_eq!(
            slot_calls(Slots::Unchecked),
            [
                (image.base + 0x1840, image.base + 0x2100),
                (image.base + 0x1846, 0x1234),
                (image.base + 0x184c, image.base + 0x1300)
            ]
        );
        assert!(slot_calls(Slots::Skipped).is_empty());
        let small_callees_outside = Callees {
            own: Own::Dropped(Follow::SmallCallees),
            ..Callees::DIRECT
        };
        let base = image.base;
        assert_eq!(
            image.callees(start + 5, small_callees_outside),
            [base + 0x1200, base + 0x1600, base + 0x1500]
        );
        let thunks = Callees {
            arm64: Arm64Rule {
                thunks: Arm64Thunks::LookedThrough,
                ..Callees::DIRECT.arm64
            },
            ..Callees::DIRECT
        };
        assert_eq!(image.callees(start, thunks), image.callees(start, Callees::DIRECT));
        assert!(image.callees(base + 0x1700, Callees::DIRECT).is_empty());
        assert_eq!(
            image.branches_of(start + 5, Callees::DIRECT),
            image.branches(start, end, Callees::DIRECT)
        );
        assert_eq!(image.slot(base + 0x2220, Slots::InImage), Some(base + 0x2100));
        assert_eq!(image.slot(base + 0x2220, Slots::InCode), None);
        assert_eq!(image.slot(base + 0x2210, Slots::InCode), Some(base + 0x1300));
        assert_eq!(image.slot(base + 0x2228, Slots::InImage), Some(base + 0x1234));
        assert_eq!(image.slot(base + 0x2228, Slots::Unchecked), Some(0x1234));
        assert_eq!(image.slot(base + 0x2210, Slots::Skipped), None);
    }

    fn arm64_branch(pc: usize, target: usize, opcode: u32) -> [u8; 4] {
        (opcode | ((target.wrapping_sub(pc) as u32 >> 2) & 0x03ff_ffff)).to_le_bytes()
    }

    fn arm64_callees_image() -> Vec<u8> {
        const BL: u32 = 0x9400_0000;
        const B: u32 = 0x1400_0000;
        const RET: u32 = 0xd65f_03c0;
        const NOP: u32 = 0xd503_201f;
        const STP_FRAME: u32 = 0xa9bf_7bfd;
        let mut memory = vec![0u8; 0x3000];
        let mut put = |at: usize, bytes: &[u8]| memory[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, &0xfeed_facfu32.to_le_bytes());
        put(4, &0x0100_000cu32.to_le_bytes());
        put(0x10, &2u32.to_le_bytes());
        put(0x14, &0xa8u32.to_le_bytes());
        put(0x20, &0x19u32.to_le_bytes());
        put(0x24, &0x98u32.to_le_bytes());
        put(0x28, b"__TEXT\0\0\0\0\0\0\0\0\0\0");
        put(0x38, &0x1_0000_0000u64.to_le_bytes());
        put(0x40, &0x3000u64.to_le_bytes());
        put(0x50, &0x3000u64.to_le_bytes());
        put(0x60, &1u32.to_le_bytes());
        put(0x68, b"__text\0\0\0\0\0\0\0\0\0\0");
        put(0x78, b"__TEXT\0\0\0\0\0\0\0\0\0\0");
        put(0x88, &0x1_0000_1000u64.to_le_bytes());
        put(0x90, &0x1000u64.to_le_bytes());
        put(0xb8, &0x26u32.to_le_bytes());
        put(0xbc, &16u32.to_le_bytes());
        put(0xc0, &0x2000u32.to_le_bytes());
        put(0xc4, &16u32.to_le_bytes());
        put(0x2000, &[0x80, 0x20, 0x80, 0x02, 0x80, 0x02, 0x80, 0x02, 0x80, 0x06, 0]);
        put(0x1000, &arm64_branch(0x1000, 0x1100, BL));
        put(0x1004, &arm64_branch(0x1004, 0x1200, BL));
        put(0x1008, &arm64_branch(0x1008, 0x1004, B));
        put(0x100c, &RET.to_le_bytes());
        put(0x1010, &arm64_branch(0x1010, 0x1300, B));
        put(0x1100, &NOP.to_le_bytes());
        put(0x1104, &arm64_branch(0x1104, 0x1400, B));
        put(0x1200, &STP_FRAME.to_le_bytes());
        put(0x1204, &arm64_branch(0x1204, 0x1500, B));
        put(0x1300, &arm64_branch(0x1300, 0x1100, BL));
        put(0x1304, &arm64_branch(0x1304, 0x1500, B));
        put(0x1308, &arm64_branch(0x1308, 0x1200, BL));
        put(0x130c, &RET.to_le_bytes());
        put(0x1600, &arm64_branch(0x1600, 0x1200, BL));
        put(0x1604, &arm64_branch(0x1604, 0x1600, B));
        put(0x1608, &arm64_branch(0x1608, 0x1300, BL));
        put(0x160c, &arm64_branch(0x160c, 0x1200, BL));
        put(0x1610, &RET.to_le_bytes());
        memory
    }

    #[test]
    fn arm64_callees_count_bl_and_b_and_look_through_outlined_thunks() {
        use super::{Arm64Jumps, Arm64Rule, Arm64Thunks, Callees, Follow, Own, Reach};
        let memory = arm64_callees_image();
        let image = super::Image::loaded(memory.as_ptr() as usize, memory.len());
        assert!(image.arm64);
        let base = image.base;
        let at = |pairs: &[(usize, usize)]| -> Vec<(usize, usize)> {
            pairs.iter().map(|&(site, to)| (base + site, base + to)).collect()
        };
        let (start, end) = (base + 0x1000, base + 0x1014);
        assert_eq!(image.function_bounds(base + 0x1010), Some((start, end)));
        assert_eq!(
            image.branches(start, end, Callees::DIRECT),
            at(&[(0x1000, 0x1100), (0x1004, 0x1200), (0x1008, 0x1004), (0x1010, 0x1300)])
        );
        assert_eq!(
            image.branches(start, end, Callees::CALLS),
            image.branches(start, end, Callees::DIRECT)
        );
        let bl_only = Callees {
            arm64: Arm64Rule {
                jumps: Arm64Jumps::Skipped,
                ..Callees::DIRECT.arm64
            },
            ..Callees::DIRECT
        };
        assert_eq!(
            image.branches(start, end, bl_only),
            at(&[(0x1000, 0x1100), (0x1004, 0x1200)])
        );
        let until_return = Callees {
            reach: Reach::FirstReturn,
            ..Callees::DIRECT
        };
        assert_eq!(
            image.branches(start, end, until_return),
            at(&[(0x1000, 0x1100), (0x1004, 0x1200), (0x1008, 0x1004)])
        );
        let exit = base + 0x1300;
        let before_exit = Callees {
            arm64: Arm64Rule {
                jumps: Arm64Jumps::EndWalkOutside,
                ..Callees::DIRECT.arm64
            },
            ..until_return
        };
        assert_eq!(
            image.callees(exit, until_return),
            [base + 0x1100, base + 0x1500, base + 0x1200]
        );
        assert_eq!(image.callees(exit, before_exit), [base + 0x1100]);
        assert_eq!(image.callees(start, before_exit), [base + 0x1100, base + 0x1200]);
        let inner_jump = base + 0x1600;
        assert_eq!(image.function_bounds(inner_jump), Some((inner_jump, base + 0x1614)));
        assert_eq!(
            image.callees(inner_jump, before_exit),
            [base + 0x1200, base + 0x1300, base + 0x1200]
        );
        let through_thunks = Callees {
            arm64: Arm64Rule {
                thunks: Arm64Thunks::LookedThrough,
                ..Callees::DIRECT.arm64
            },
            ..Callees::OUTSIDE_DIRECT
        };
        assert_eq!(
            image.callees(start, through_thunks),
            [base + 0x1100, base + 0x1400, base + 0x1200, base + 0x1300]
        );
        let through_small = Callees {
            own: Own::Dropped(Follow::SmallCallees),
            ..Callees::DIRECT
        };
        assert_eq!(
            image.callees(start, through_small),
            [
                base + 0x1100,
                base + 0x1400,
                base + 0x1200,
                base + 0x1500,
                base + 0x1300,
                base + 0x1100,
                base + 0x1500,
                base + 0x1200
            ]
        );
        assert_eq!(
            image.branches_of(inner_jump, through_small),
            at(&[
                (0x1600, 0x1200),
                (0x1600, 0x1500),
                (0x1608, 0x1300),
                (0x1608, 0x1100),
                (0x1608, 0x1500),
                (0x1608, 0x1200),
                (0x160c, 0x1200),
                (0x160c, 0x1500)
            ])
        );
    }

    #[test]
    fn the_chooser_names_each_outcome() {
        use super::{Chosen, Survivors, choose};
        let check = |n: u32| {
            if n.is_multiple_of(2) {
                Ok(n / 2)
            } else {
                Err(format!("{n} is odd"))
            }
        };
        assert_eq!(choose([1, 4, 5], Survivors::One, check), Chosen::One(2));
        assert_eq!(choose([2, 4], Survivors::One, check), Chosen::Ambiguous(2));
        assert_eq!(choose([4, 4, 3], Survivors::One, check), Chosen::Ambiguous(2));
        assert_eq!(choose([4, 4, 3], Survivors::Agree, check), Chosen::One(2));
        assert_eq!(choose([4, 6], Survivors::Agree, check), Chosen::Ambiguous(2));
        assert_eq!(
            choose([1, 3], Survivors::One, check),
            Chosen::Refused {
                candidates: 2,
                last: "3 is odd".to_owned()
            }
        );
        assert_eq!(choose([], Survivors::One, check), Chosen::NoCandidates);
        assert_eq!(
            choose([1], Survivors::One, check).named("half"),
            Err("half not found (1 candidates, last: 1 is odd)".to_owned())
        );
        assert_eq!(
            choose([2, 6], Survivors::One, check).named("half"),
            Err("half not unique (2 matches)".to_owned())
        );
    }

    #[test]
    fn arm64_adrp_step_matches_general_decoder() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let pc = 0x1_0000_2000usize;
        let page = 0x1_0500_0000usize;
        for _ in 0..50_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let w = (seed >> 32) as u32;
            let rd = (seed & 31) as u8;
            let ins = crate::utils::arm64::decode(w, pc);
            let expected = (
                super::arm64_adrp_target(ins, rd, page),
                super::arm64_kills_adrp_reg(w, ins, rd),
            );
            let actual = super::arm64_adrp_step(w, rd, page);
            assert_eq!(actual, expected, "word={w:#010x} rd={rd} ins={ins:?}");
        }
        // Explicitly test key instruction families (ADD/SUB, LDR/STR, LDUR/STUR, STP/LDP, branches, returns).
        for w in [
            0x9100_4108u32, // add x8, x8, #0x10
            0xd100_4108,    // sub x8, x8, #0x10
            0xf100_4108,    // subs x8, x8, #0x10 (flags=true)
            0xf940_0500,    // ldr x0, [x8, #8]
            0x3900_4108,    // strb w8, [x8, #0x10]
            0x3801_0100,    // sturb w0, [x8, #0x10]
            0x385f_0100,    // ldurb w0, [x8, #-0x10]
            0xf840_8500,    // ldr x0, [x8], #8
            0xa940_2100,    // ldp x0, x8, [x8]
            0xa900_2108,    // stp x8, x8, [x8]
            0x3400_0048,    // cbz w8, +8
            0x3600_0048,    // tbz w8, #0, +8
            0x5400_0040,    // b.eq +8
            0x1400_0010,    // b +0x40
            0x9400_0010,    // bl +0x40
            0xd61f_0100,    // br x8
            0xd65f_03c0,    // ret
        ] {
            for rd in [0u8, 8, 31] {
                let ins = crate::utils::arm64::decode(w, pc);
                let expected = (
                    super::arm64_adrp_target(ins, rd, page),
                    super::arm64_kills_adrp_reg(w, ins, rd),
                );
                assert_eq!(super::arm64_adrp_step(w, rd, page), expected, "word={w:#010x} rd={rd}");
            }
        }
    }

    #[test]
    fn radix_sort_matches_unstable_sort_for_monotonic_sites() {
        let mut seed = 0xdead_beef_cafe_babeu64;
        let mut entries = Vec::with_capacity(4096);
        for site in 0..4096u32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let target = (seed >> 32) as u32;
            entries.push((target as u64) << 32 | site as u64);
        }
        // Include bounds whose XOR has zero bytes while interior keys differ in those bytes.
        entries[0] = 0x0000_0000u64 << 32;
        entries[1] = 0x0100_0000u64 << 32 | 1;
        let mut expected = entries.clone();
        expected.sort_unstable();
        super::radix_sort_by_high32(&mut entries);
        assert_eq!(entries, expected);

        // Specifically test keys bounded by 0x0000_0000..=0x1500_0000 (min ^ max has zero low bytes).
        let mut bounded: Vec<u64> = (0..2048u32)
            .map(|site| {
                let target = match site {
                    0 => 0x0000_0000,
                    1 => 0x1500_0000,
                    _ => (site.wrapping_mul(2654435761) & 0x00ff_ffff) + 0x100,
                };
                (target as u64) << 32 | site as u64
            })
            .collect();
        let mut expected_bounded = bounded.clone();
        expected_bounded.sort_unstable();
        super::radix_sort_by_high32(&mut bounded);
        assert_eq!(bounded, expected_bounded);
    }

    #[test]
    fn arm64_byte_stores_and_masked_words_round_trip_through_cache() {
        let mut memory = arm64_callees_image();
        // Add LC_UUID so the image is cacheable.
        memory[0x10..0x14].copy_from_slice(&3u32.to_le_bytes());
        memory[0x14..0x18].copy_from_slice(&0xc0u32.to_le_bytes());
        memory[0xc8..0xcc].copy_from_slice(&0x1bu32.to_le_bytes());
        memory[0xcc..0xd0].copy_from_slice(&24u32.to_le_bytes());
        memory[0xd0..0xe0].copy_from_slice(&[7; 16]);
        // Put strb w0, [x1, #0x42] at 0x1020, sturb w2, [x3, #0x42] at 0x1024, and w8, w0, #0x1c at 0x1028,
        // and a word pair (0x1e2e_1001 followed 8 bytes later by 0x1e20_1001) across a 64-byte NEON boundary.
        let strb = 0x3900_0000u32 | (0x42 << 10) | (1 << 5);
        let sturb = 0x3800_0000u32 | (0x42 << 12) | (3 << 5) | 2;
        let and_1c = 0x121e_0808u32;
        let pair_a = 0x1e2e_1001u32;
        let pair_b = 0x1e20_1001u32;
        memory[0x1020..0x1024].copy_from_slice(&strb.to_le_bytes());
        memory[0x1024..0x1028].copy_from_slice(&sturb.to_le_bytes());
        memory[0x1028..0x102c].copy_from_slice(&and_1c.to_le_bytes());
        memory[0x103c..0x1040].copy_from_slice(&pair_a.to_le_bytes());
        memory[0x1044..0x1048].copy_from_slice(&pair_b.to_le_bytes());

        let image = super::Image::loaded(memory.as_ptr() as usize, memory.len());
        assert_eq!(
            image.byte_store_offsets(0x42),
            Some(vec![image.base + 0x1020, image.base + 0x1024])
        );
        assert_eq!(
            image.find_arm64_words(0x7F9F_FFE0, 0x121E_0800),
            Some(vec![image.base + 0x1028])
        );
        assert_eq!(
            image.find_arm64_word_pair(pair_a, pair_b, 16),
            Some(vec![image.base + 0x103c])
        );
        let saved = image.snapshot().unwrap();

        let rebased = super::Image::loaded(memory.as_ptr() as usize, memory.len());
        assert_eq!(rebased.restore(&saved), Ok(3));
        assert_eq!(
            rebased.byte_store_offsets(0x42),
            Some(vec![rebased.base + 0x1020, rebased.base + 0x1024])
        );
        assert_eq!(
            rebased.find_arm64_words(0x7F9F_FFE0, 0x121E_0800),
            Some(vec![rebased.base + 0x1028])
        );
        assert_eq!(
            rebased.find_arm64_word_pair(pair_a, pair_b, 16),
            Some(vec![rebased.base + 0x103c])
        );
        assert_eq!(rebased.snapshot(), None);
    }

    #[test]
    fn cached_locate_round_trips_verifies_bytes_and_rejects_mismatched_fingerprint() {
        let mut memory = amd64_image(0x2100);
        memory[0x1080..0x1090].copy_from_slice(&[
            0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0x05, 0x10, 0x00, 0x00, 0x00, 0xc3,
        ]);
        let ptr_target = memory.as_ptr() as usize + 0x2100;
        memory[0x2200..0x2208].copy_from_slice(&ptr_target.to_le_bytes());
        let image = loaded(&mut memory);
        let mut runs = 0usize;
        let first = image
            .cached_locate(
                "demo::target",
                |&(code, table, off, flag): &(usize, usize, usize, bool), w| {
                    w.code(code);
                    w.addr(table);
                    w.usize(off);
                    w.bool(flag);
                },
                |r| Some((r.code()?, r.addr()?, r.usize()?, r.bool()?)),
                || {
                    runs += 1;
                    Ok((image.base + 0x1080, image.base + 0x2200, 0x38, true))
                },
            )
            .unwrap();
        assert_eq!(first, (image.base + 0x1080, image.base + 0x2200, 0x38, true));
        assert_eq!(runs, 1);
        let err = image.cached_locate::<usize>(
            "demo::missing",
            |&a, w| w.code(a),
            |r| r.code(),
            || Err("absent on this build".to_owned()),
        );
        assert_eq!(err, Err("absent on this build".to_owned()));
        let saved = image.snapshot().unwrap();

        // Warm launch at a DIFFERENT base (ASLR slide!) reuses both pointer-proved Ok and Err entries.
        let mut second = memory.clone();
        let rebased_ptr_target = second.as_ptr() as usize + 0x2100;
        second[0x2200..0x2208].copy_from_slice(&rebased_ptr_target.to_le_bytes());
        let warm = loaded(&mut second);
        assert_eq!(warm.restore(&saved), Ok(2));
        let mut warm_runs = 0usize;
        let got = warm
            .cached_locate(
                "demo::target",
                |&(code, table, off, flag): &(usize, usize, usize, bool), w| {
                    w.code(code);
                    w.addr(table);
                    w.usize(off);
                    w.bool(flag);
                },
                |r| Some((r.code()?, r.addr()?, r.usize()?, r.bool()?)),
                || {
                    warm_runs += 1;
                    Ok((warm.base + 0x1080, warm.base + 0x2200, 0x99, false))
                },
            )
            .unwrap();
        assert_eq!(got, (warm.base + 0x1080, warm.base + 0x2200, 0x38, true));
        assert_eq!(warm_runs, 0);
        let warm_err = warm.cached_locate::<usize>(
            "demo::missing",
            |&a, w| w.code(a),
            |r| r.code(),
            || {
                warm_runs += 1;
                Ok(warm.base + 0x1080)
            },
        );
        assert_eq!(warm_err, Err("absent on this build".to_owned()));
        assert_eq!(warm_runs, 0);
        assert_eq!(warm.snapshot(), None);

        // Mutating one byte at the proved target invalidates the entry and reruns locate.
        let mut mutated = memory.clone();
        let mutated_ptr_target = mutated.as_ptr() as usize + 0x2100;
        mutated[0x2200..0x2208].copy_from_slice(&mutated_ptr_target.to_le_bytes());
        mutated[0x1084] ^= 0xff;
        let stale = loaded(&mut mutated);
        assert_eq!(stale.restore(&saved), Ok(2));
        let mut stale_runs = 0usize;
        let recomputed = stale
            .cached_locate(
                "demo::target",
                |&(code, table, off, flag): &(usize, usize, usize, bool), w| {
                    w.code(code);
                    w.addr(table);
                    w.usize(off);
                    w.bool(flag);
                },
                |r| Some((r.code()?, r.addr()?, r.usize()?, r.bool()?)),
                || {
                    stale_runs += 1;
                    Ok((stale.base + 0x1080, stale.base + 0x2200, 0x44, false))
                },
            )
            .unwrap();
        assert_eq!(recomputed, (stale.base + 0x1080, stale.base + 0x2200, 0x44, false));
        assert_eq!(stale_runs, 1);
        assert!(stale.snapshot().is_some());

        let mut other_loader = saved.clone();
        *other_loader.last_mut().unwrap() ^= 1;
        let mut third = memory.clone();
        let rebuilt = loaded(&mut third);
        assert_eq!(rebuilt.restore(&other_loader), Ok(1));
        let mut damaged = saved;
        let offset = damaged.len() - 8 - 4 - 2 * 8;
        damaged[offset] ^= 1;
        assert_eq!(rebuilt.restore(&damaged), Ok(1));
    }

    #[test]
    fn cached_code_sites_rebase_and_require_matching_proofs() {
        let mut memory = amd64_image(0x2100);
        let image = loaded(&mut memory);
        image
            .cached_locate(
                "sites",
                |sites: &Vec<usize>, w| w.code_slice(sites),
                |r| r.code_slice(),
                || Ok(vec![image.base + 0x1080, image.base + 0x1090]),
            )
            .unwrap();
        let mut second = memory.clone();
        let warm = loaded(&mut second);
        assert_eq!(warm.restore(&image.snapshot().unwrap()), Ok(1));
        let sites = warm
            .cached_locate(
                "sites",
                |sites: &Vec<usize>, w| w.code_slice(sites),
                |r| r.code_slice(),
                || Err("cache miss".to_owned()),
            )
            .unwrap();
        assert_eq!(sites, [warm.base + 0x1080, warm.base + 0x1090]);
        let mut reader = super::ResolvedReader {
            image: &warm,
            proofs: &[],
            words: &[0x1080, u64::MAX],
            bytes: &[],
        };
        assert_eq!(reader.code(), None);
        assert_eq!(reader.count(), None);
    }

    #[test]
    #[ignore = "Release timing, run with --nocapture."]
    fn times_loading_and_the_reference_index() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let started = std::time::Instant::now();
            let Some((_memory, image)) = load(variable) else {
                continue;
            };
            println!("{variable}: load {:?}", started.elapsed());
            let location = image.locations_at_column(b"ops/typing.rs", 14)[0];
            for _ in 0..2 {
                let started = std::time::Instant::now();
                let function = image.function_start(image.lea_refs(location)[0]).unwrap();
                image.call_refs(function);
                println!(
                    "{variable}: lea_refs, function_start, call_refs {:?}",
                    started.elapsed()
                );
            }
            let (calls, loads) = (
                image.index.calls.lock().unwrap().as_ref().unwrap().len(),
                image.index.loads.lock().unwrap().as_ref().unwrap().len(),
            );
            println!("{variable}: index {calls} calls, {loads} loads");
        }
    }
}
