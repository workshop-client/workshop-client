//! Static access-gate override for the inspected Phoenix Android library.
//!
//! Phoenix evaluates account access through one native function that returns
//! `1` for allowed, `0` for denied and `2` for the "no access" screen. The
//! library is identified by its GNU build id and the exact function bytes, then
//! the entry is replaced with `mov w0, #1; ret`, so the evaluator reports
//! access without running. This mirrors the desktop override in
//! `src/phoenix/access.rs`, but patches the packaged library instead of a
//! running process.

use anyhow::{Context, Result, bail};

pub(crate) const LIBRARY: &str = "lib/arm64-v8a/liblibdiscord_wasm_host.so";

const BUILD_ID: &[u8] = &[
    0xd4, 0x66, 0x81, 0x6d, 0x18, 0xad, 0xd3, 0xa8, 0x5a, 0xba, 0xbe, 0x9b, 0x30, 0x71, 0x8e, 0x0b,
    0x0a, 0xdb, 0x18, 0x75,
];
const EVALUATOR: u64 = 0x2b14ce0;
const ORIGINAL: &[u8] = &[0x08, 0xc5, 0x91, 0x52, 0x08, 0x00, 0x08, 0x8b];
// `mov w0, #1; ret`
const REPLACEMENT: &[u8] = &[0x20, 0x00, 0x80, 0x52, 0xc0, 0x03, 0x5f, 0xd6];

const PT_LOAD: u32 = 1;
const PT_NOTE: u32 = 4;

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    let slice = bytes
        .get(offset..offset + 2)
        .context("truncated ELF header")?;
    Ok(u16::from_le_bytes(slice.try_into()?))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let slice = bytes
        .get(offset..offset + 4)
        .context("truncated ELF header")?;
    Ok(u32::from_le_bytes(slice.try_into()?))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64> {
    let slice = bytes
        .get(offset..offset + 8)
        .context("truncated ELF header")?;
    Ok(u64::from_le_bytes(slice.try_into()?))
}

fn program_headers(elf: &[u8]) -> Result<Vec<Segment>> {
    let phoff = read_u64(elf, 0x20)? as usize;
    let phentsize = read_u16(elf, 0x36)? as usize;
    let phnum = read_u16(elf, 0x38)? as usize;
    if phentsize < 56 {
        bail!("unexpected ELF program header size {phentsize}");
    }
    let mut segments = Vec::with_capacity(phnum);
    for index in 0..phnum {
        let base = phoff + index * phentsize;
        segments.push(Segment {
            kind: read_u32(elf, base)?,
            offset: read_u64(elf, base + 8)?,
            vaddr: read_u64(elf, base + 16)?,
            filesz: read_u64(elf, base + 32)?,
        });
    }
    Ok(segments)
}

struct Segment {
    kind: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
}

fn build_id(elf: &[u8]) -> Result<Vec<u8>> {
    for segment in program_headers(elf)? {
        if segment.kind != PT_NOTE {
            continue;
        }
        let start = segment.offset as usize;
        let end = start + segment.filesz as usize;
        let mut cursor = start;
        while cursor + 12 <= end {
            let namesz = read_u32(elf, cursor)? as usize;
            let descsz = read_u32(elf, cursor + 4)? as usize;
            let kind = read_u32(elf, cursor + 8)?;
            let name_start = cursor + 12;
            let name_end = name_start + namesz;
            let desc_start = name_end.next_multiple_of(4);
            let desc_end = desc_start + descsz;
            if desc_end > end {
                break;
            }
            if kind == 3 && elf.get(name_start..name_end) == Some(b"GNU\0") {
                return Ok(elf[desc_start..desc_end].to_vec());
            }
            cursor = desc_end.next_multiple_of(4);
        }
    }
    bail!("Phoenix library has no GNU build id")
}

fn file_offset(elf: &[u8], vaddr: u64) -> Result<usize> {
    for segment in program_headers(elf)? {
        if segment.kind != PT_LOAD {
            continue;
        }
        if (segment.vaddr..segment.vaddr + segment.filesz).contains(&vaddr) {
            let delta = vaddr - segment.vaddr;
            return Ok((segment.offset + delta) as usize);
        }
    }
    bail!("address {vaddr:#x} is not backed by a loaded segment")
}

/// Patch `so` in place. Returns the virtual address of the patched evaluator.
pub(crate) fn apply(so: &mut [u8]) -> Result<u64> {
    if so.get(..4) != Some(b"\x7fELF") || so.get(4) != Some(&2) || so.get(5) != Some(&1) {
        bail!("Phoenix library is not a little-endian ELF64 object");
    }
    let id = build_id(so)?;
    if id != BUILD_ID {
        bail!("unsupported Phoenix library build; access override skipped");
    }
    let offset = file_offset(so, EVALUATOR)?;
    let end = offset + ORIGINAL.len();
    if so.get(offset..end) != Some(ORIGINAL) {
        bail!("access evaluator bytes differ; override skipped");
    }
    so[offset..end].copy_from_slice(REPLACEMENT);
    Ok(EVALUATOR)
}
