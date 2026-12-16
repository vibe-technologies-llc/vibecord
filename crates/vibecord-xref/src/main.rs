mod elf;
mod index;

use std::{
    io::{self, Write},
    num::ParseIntError,
    path::PathBuf,
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use iced_x86::{Decoder, DecoderOptions, Formatter, IntelFormatter, Mnemonic, OpKind};

use crate::{
    elf::{Elf, ElfError, u64_at},
    index::{Index, Reference},
};

const DATA_REFERENCE_LIMIT: usize = 40;
const STRING_MATCH_LIMIT: usize = 20;
const MAX_INSTRUCTION_LEN: usize = 15;

#[derive(Debug, thiserror::Error)]
enum XrefError {
    #[error(transparent)]
    Elf(#[from] ElfError),
    #[error("writing the output failed")]
    Output(#[from] io::Error),
}

impl XrefError {
    fn is_closed_output(&self) -> bool {
        matches!(self, Self::Output(error) if error.kind() == io::ErrorKind::BrokenPipe)
    }
}

#[derive(Parser)]
#[command(about = "Cross-references for a stripped Phoenix client binary")]
struct Cli {
    #[arg(long, env = "VIBECORD_XREF_BINARY")]
    binary: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Sections,
    Strings {
        text: String,
    },
    StringRefs {
        text: String,
        #[arg(long, value_parser = hex, default_value = "0")]
        back: u64,
    },
    Refs {
        #[arg(value_parser = hex)]
        address: u64,
        #[arg(value_parser = hex, default_value = "1")]
        len: u64,
    },
    Function {
        #[arg(value_parser = hex)]
        address: u64,
        #[arg(long)]
        disassemble: bool,
    },
    Disassemble {
        #[arg(value_parser = hex)]
        address: u64,
        #[arg(default_value = "60")]
        count: usize,
    },
    Callees {
        #[arg(value_parser = hex)]
        address: u64,
    },
    Words {
        #[arg(value_parser = hex)]
        address: u64,
        #[arg(default_value = "8")]
        count: u64,
    },
}

fn hex(text: &str) -> Result<u64, ParseIntError> {
    u64::from_str_radix(text.trim_start_matches("0x"), 16)
}

fn describe(elf: &Elf, address: u64) -> String {
    let section = elf.section_of(address).unwrap_or("?");

    if section == ".rodata" {
        return format!("str {:?}", elf.text_preview(address));
    }

    let Some(pointee) = elf.relocated.get(&address) else {
        return section.to_owned();
    };

    match elf.section_of(*pointee) {
        Some(".rodata") => format!("{section} -> {pointee:#x} {:?}", elf.text_preview(*pointee)),
        Some(".text") => format!("{section} -> fn {pointee:#x}"),
        _ => format!("{section} -> {pointee:#x}"),
    }
}

fn print_reference(
    out: &mut impl Write,
    elf: &Elf,
    reference: &Reference,
    indent: &str,
) -> io::Result<()> {
    let (start, end) = elf.function_of(reference.site).unwrap_or_default();

    writeln!(
        out,
        "{indent}{:#x} -> {:#x} {:?} in fn {start:#x} ({} bytes)",
        reference.site,
        reference.target,
        reference.kind,
        end - start
    )
}

fn print_references(
    out: &mut impl Write,
    elf: &Elf,
    index: &Index,
    start: u64,
    end: u64,
) -> io::Result<()> {
    for reference in index.to(start, end) {
        print_reference(out, elf, reference, "  code ")?;
    }

    let from = elf.relative.partition_point(|entry| entry.0 < start);

    for (pointee, slot) in elf.relative[from..]
        .iter()
        .take_while(|entry| entry.0 < end)
        .take(DATA_REFERENCE_LIMIT)
    {
        writeln!(
            out,
            "  data {slot:#x} holds {pointee:#x} ({})",
            elf.section_of(*slot).unwrap_or("?")
        )?;

        for reference in index.to(slot.saturating_sub(16), slot + 8) {
            print_reference(out, elf, reference, "    code ")?;
        }
    }

    Ok(())
}

fn disassemble(
    out: &mut impl Write,
    elf: &Elf,
    start: u64,
    count: usize,
    end: Option<u64>,
) -> io::Result<()> {
    let len = end.map_or(count.saturating_mul(MAX_INSTRUCTION_LEN), |end| {
        (end - start) as usize
    });

    let Some(code) = elf.bytes(start, len) else {
        return Ok(());
    };

    let mut decoder = Decoder::with_ip(64, code, start, DecoderOptions::NONE);
    let mut formatter = IntelFormatter::new();
    let mut text = String::new();

    for instruction in decoder.iter().take(count) {
        text.clear();
        formatter.format(&instruction, &mut text);

        let note = if instruction.is_ip_rel_memory_operand() {
            describe(elf, instruction.ip_rel_memory_address())
        } else if matches!(instruction.mnemonic(), Mnemonic::Call | Mnemonic::Jmp)
            && instruction.op0_kind() == OpKind::NearBranch64
        {
            format!("fn {:#x}", instruction.near_branch64())
        } else {
            String::new()
        };

        writeln!(out, "{:#x}: {text:<56} {note}", instruction.ip())?;
    }

    Ok(())
}

fn run(cli: Cli) -> Result<(), XrefError> {
    let elf = Elf::load(cli.binary)?;
    let mut stdout = io::stdout().lock();

    let out = &mut stdout;

    match cli.command {
        Command::Sections => {
            for section in &elf.sections {
                writeln!(
                    out,
                    "{:<24} {:#x} {:#x} {:#x}",
                    section.name, section.address, section.offset, section.size
                )?;
            }

            writeln!(
                out,
                "{} functions, {} relative relocations",
                elf.functions.len(),
                elf.relative.len()
            )?;
        }

        Command::Strings { text } => {
            let rodata = elf.section(".rodata")?;
            let haystack = elf
                .bytes(rodata.address, rodata.size as usize)
                .unwrap_or_default();

            for offset in memchr::memmem::find_iter(haystack, text.as_bytes()).take(50) {
                let address = rodata.address + offset as u64;

                writeln!(out, "{address:#x} {:?}", elf.text_preview(address))?;
            }
        }

        Command::StringRefs { text, back } => {
            let index = Index::build(&elf)?;
            let rodata = elf.section(".rodata")?;
            let haystack = elf
                .bytes(rodata.address, rodata.size as usize)
                .unwrap_or_default();

            for offset in
                memchr::memmem::find_iter(haystack, text.as_bytes()).take(STRING_MATCH_LIMIT)
            {
                let address = rodata.address + offset as u64;

                writeln!(out, "== {address:#x} {:?}", elf.text_preview(address))?;
                print_references(
                    out,
                    &elf,
                    &index,
                    address - back,
                    address + text.len() as u64,
                )?;
            }
        }

        Command::Refs { address, len } => {
            let index = Index::build(&elf)?;

            print_references(out, &elf, &index, address, address + len)?;
        }

        Command::Function {
            address,
            disassemble: listing,
        } => {
            if let Some((start, end)) = elf.function_of(address) {
                writeln!(out, "fn {start:#x}..{end:#x} ({} bytes)", end - start)?;

                if listing {
                    disassemble(out, &elf, start, usize::MAX, Some(end))?;
                }
            }
        }

        Command::Disassemble { address, count } => disassemble(out, &elf, address, count, None)?,

        Command::Callees { address } => {
            let index = Index::build(&elf)?;

            if let Some((start, end)) = elf.function_of(address) {
                for reference in index.within(start, end) {
                    writeln!(
                        out,
                        "  {:#x} {:?} -> {:#x} {}",
                        reference.site,
                        reference.kind,
                        reference.target,
                        describe(&elf, reference.target)
                    )?;
                }
            }
        }

        Command::Words { address, count } => {
            for word in 0..count {
                let at = address + word * 8;
                let raw = elf
                    .bytes(at, 8)
                    .and_then(|bytes| u64_at(bytes, 0).ok())
                    .unwrap_or_default();

                writeln!(out, "{at:#x}: {raw:#018x} {}", describe(&elf, at))?;
            }
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is_closed_output() => ExitCode::SUCCESS,

        Err(error) => {
            eprintln!("vibecord-xref: {error}");

            let mut source = std::error::Error::source(&error);

            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }

            ExitCode::FAILURE
        }
    }
}
