#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use flate2::bufread::DeflateDecoder;
use object::Endianness;
use object::elf::{self, FileHeader64};
use object::read::elf::{FileHeader, ProgramHeader};
use oem_cp::{code_table::DECODING_TABLE_CP437, decode_string_complete_table};
use rawzip::{CompressionMethod, ZipArchive};

const PAGE_SIZE: u64 = 16 * 1024;
const MAX_CENTRAL_FIELDS: usize = 3 * u16::MAX as usize;
const MAX_LOCAL_FIELDS: usize = 2 * u16::MAX as usize;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    #[arg(value_name = "AAB")]
    bundle: PathBuf,
}

fn main() -> ExitCode {
    let Args { bundle } = Args::parse();
    match run(&bundle) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}: {error:#}", bundle.display());
            ExitCode::FAILURE
        }
    }
}

fn run(path: &Path) -> Result<()> {
    let report = inspect_bundle(path)?;
    let mut stdout = io::stdout().lock();
    for (name, alignment) in report {
        writeln!(
            stdout,
            "16kb: {name} LOAD=2**{} RELRO={}",
            alignment.load_exponent,
            alignment.relro.label()
        )?;
    }
    stdout.flush()?;
    Ok(())
}

fn inspect_bundle(path: &Path) -> Result<BTreeMap<String, Alignment>> {
    let mut central_fields = vec![0; MAX_CENTRAL_FIELDS];
    let mut local_fields = vec![0; MAX_LOCAL_FIELDS];
    let archive = ZipArchive::from_file(File::open(path)?, &mut central_fields)?;
    let mut entries = archive.entries(&mut central_fields);
    let mut count = 0;
    let mut libraries = BTreeMap::new();

    while let Some(header) = entries.next_entry()? {
        count += 1;
        let raw_name = header.file_path().as_bytes();
        let name = if header.flags().is_utf8() {
            Cow::Borrowed(str::from_utf8(raw_name)?)
        } else {
            Cow::Owned(decode_string_complete_table(
                raw_name,
                &DECODING_TABLE_CP437,
            ))
        };
        let name = name.split('\0').next().unwrap_or_default();
        let library = match library_abi(name) {
            Some(abi) => match libraries.entry(name.to_owned()) {
                Entry::Occupied(_) => bail!("duplicate native library {name}"),
                Entry::Vacant(slot) => Some((abi, slot)),
            },
            None => None,
        };

        let check = || -> Result<()> {
            let entry = archive.get_entry(header.wayfinder())?;
            let local = entry.local_header(&mut local_fields)?;
            if local.file_path().as_bytes() != raw_name {
                bail!("ZIP entry name differs in its local header");
            }
            if header.flags().is_encrypted() || local.flags().is_encrypted() {
                bail!("encrypted ZIP entry");
            }
            if entry.compressed_data_range().1 > archive.directory_offset() {
                bail!("ZIP entry overlaps the central directory");
            }
            let mut bytes = Vec::new();
            let mut sink = io::sink();
            let output: &mut dyn Write = if library.is_some() {
                &mut bytes
            } else {
                &mut sink
            };
            match header.compression_method() {
                CompressionMethod::STORE => {
                    io::copy(&mut entry.verifying_reader(entry.reader()), output)?;
                }
                CompressionMethod::DEFLATE => {
                    let decoder = DeflateDecoder::new(BufReader::new(entry.reader()));
                    io::copy(&mut entry.verifying_reader(decoder), output)?;
                }
                method => bail!("unsupported ZIP compression method {method:?}"),
            }
            if let Some((abi, slot)) = library {
                slot.insert(inspect_elf(&bytes, abi)?);
            }
            Ok(())
        };
        check().with_context(|| name.to_owned())?;
    }

    if count != archive.entries_hint() {
        bail!("ZIP central directory entry count does not match");
    }
    if libraries.is_empty() {
        bail!("contains no 64-bit native libraries");
    }
    Ok(libraries)
}

struct Abi {
    name: &'static str,
    machine: elf::Machine,
}

const ABIS: [Abi; 2] = [
    Abi {
        name: "arm64-v8a",
        machine: elf::EM_AARCH64,
    },
    Abi {
        name: "x86_64",
        machine: elf::EM_X86_64,
    },
];

fn library_abi(name: &str) -> Option<&'static Abi> {
    let (module, library) = name.split_once("/lib/")?;
    let (abi, file) = library.split_once('/')?;
    if matches!(module, "" | "." | "..")
        || module.contains('/')
        || file.contains('/')
        || !file.ends_with(".so")
    {
        return None;
    }
    ABIS.iter().find(|candidate| candidate.name == abi)
}

enum Relro {
    Absent,
    Aligned,
    OwnLoadSegment,
}

impl Relro {
    fn label(&self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Aligned => "aligned",
            Self::OwnLoadSegment => "own-LOAD-segment",
        }
    }
}

struct Alignment {
    load_exponent: u32,
    relro: Relro,
}

fn inspect_elf(bytes: &[u8], abi: &Abi) -> Result<Alignment> {
    let expected = || format!("expected a 64-bit ELF for {}", abi.name);
    let header = FileHeader64::<Endianness>::parse(bytes).with_context(expected)?;
    let endian = header.endian()?;
    ensure!(
        header.e_machine(endian) == abi.machine
            && (abi.machine != elf::EM_AARCH64 || header.is_little_endian()),
        "{}",
        expected()
    );
    let headers = header.program_headers(endian, bytes)?;
    let loads = || {
        headers
            .iter()
            .filter(|segment| segment.p_type(endian) == elf::PT_LOAD)
    };
    let mut minimum: Option<u64> = None;
    for segment in loads() {
        let align = segment.p_align(endian);
        if align < PAGE_SIZE || !align.is_power_of_two() {
            bail!("LOAD alignment {align:#x} is invalid or below 16KB");
        }
        minimum = Some(minimum.map_or(align, |current| current.min(align)));
    }
    let load_exponent = minimum.context("has no LOAD segments")?.trailing_zeros();

    let mut relros = headers
        .iter()
        .filter(|segment| segment.p_type(endian) == elf::PT_GNU_RELRO);
    let relro = match (relros.next(), relros.next()) {
        (None, _) => Relro::Absent,
        (Some(_), Some(_)) => bail!("has multiple GNU_RELRO segments"),
        (Some(segment), None) => {
            let start = segment.p_vaddr(endian);
            let size = segment.p_memsz(endian);
            let remainder = (u128::from(start) + u128::from(size)) % u128::from(PAGE_SIZE);
            if remainder == 0 {
                Relro::Aligned
            } else if loads()
                .any(|load| load.p_vaddr(endian) == start && load.p_memsz(endian) == size)
            {
                Relro::OwnLoadSegment
            } else {
                bail!("GNU_RELRO (VirtAddr+MemSiz) % 0x4000 = {remainder:#x}");
            }
        }
    };
    Ok(Alignment {
        load_exponent,
        relro,
    })
}
