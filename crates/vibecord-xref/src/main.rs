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
const STRING_REFERENCE_LIMIT: usize = 20;
const STRING_LIMIT: usize = 50;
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
        #[arg(long, help = "Show at most this many matches, 50 unless given")]
        limit: Option<usize>,
    },
    StringRefs {
        text: String,
        #[arg(long, value_parser = hex, default_value = "0")]
        back: u64,
        #[arg(
            long,
            help = "Show at most this many matches, 20 unless given, and data references of each, 40 unless given"
        )]
        limit: Option<usize>,
    },
    Refs {
        #[arg(value_parser = hex)]
        address: u64,
        #[arg(value_parser = hex, default_value = "1")]
        len: u64,
        #[arg(long, help = "Show at most this many data references, 40 unless given")]
        limit: Option<usize>,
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

fn first_of<T>(mut items: impl Iterator<Item = T>, limit: usize) -> (Vec<T>, usize) {
    let shown = items.by_ref().take(limit).collect();

    (shown, items.count())
}

fn print_left_out(out: &mut impl Write, matches: usize, data: usize) -> io::Result<()> {
    let left_out: Vec<String> = [(matches, "matches"), (data, "data references")]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} more {what}"))
        .collect();

    if left_out.is_empty() {
        return Ok(());
    }

    writeln!(
        out,
        "left out: {}; --limit shows more",
        left_out.join(" and ")
    )
}

fn print_references(
    out: &mut impl Write,
    elf: &Elf,
    index: &Index,
    start: u64,
    end: u64,
    limit: usize,
) -> io::Result<usize> {
    for reference in index.to(start, end) {
        print_reference(out, elf, reference, "  code ")?;
    }

    let from = elf.relative.partition_point(|entry| entry.0 < start);

    let (shown, left_out) = first_of(
        elf.relative[from..]
            .iter()
            .take_while(|entry| entry.0 < end),
        limit,
    );

    for (pointee, slot) in shown {
        writeln!(
            out,
            "  data {slot:#x} holds {pointee:#x} ({})",
            elf.section_of(*slot).unwrap_or("?")
        )?;

        for reference in index.to(slot.saturating_sub(16), slot + 8) {
            print_reference(out, elf, reference, "    code ")?;
        }
    }

    Ok(left_out)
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

fn run(cli: Cli, out: &mut impl Write) -> Result<(), XrefError> {
    let elf = Elf::load(cli.binary)?;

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

        Command::Strings { text, limit } => {
            let rodata = elf.section(".rodata")?;
            let haystack = elf
                .bytes(rodata.address, rodata.size as usize)
                .unwrap_or_default();

            let (shown, left_out) = first_of(
                memchr::memmem::find_iter(haystack, text.as_bytes()),
                limit.unwrap_or(STRING_LIMIT),
            );

            for offset in shown {
                let address = rodata.address + offset as u64;

                writeln!(out, "{address:#x} {:?}", elf.text_preview(address))?;
            }

            print_left_out(out, left_out, 0)?;
        }

        Command::StringRefs { text, back, limit } => {
            let index = Index::build(&elf)?;
            let rodata = elf.section(".rodata")?;
            let haystack = elf
                .bytes(rodata.address, rodata.size as usize)
                .unwrap_or_default();

            let (shown, left_out) = first_of(
                memchr::memmem::find_iter(haystack, text.as_bytes()),
                limit.unwrap_or(STRING_REFERENCE_LIMIT),
            );
            let mut data_left_out = 0;

            for offset in shown {
                let address = rodata.address + offset as u64;

                writeln!(out, "== {address:#x} {:?}", elf.text_preview(address))?;
                data_left_out += print_references(
                    out,
                    &elf,
                    &index,
                    address - back,
                    address + text.len() as u64,
                    limit.unwrap_or(DATA_REFERENCE_LIMIT),
                )?;
            }

            print_left_out(out, left_out, data_left_out)?;
        }

        Command::Refs {
            address,
            len,
            limit,
        } => {
            let index = Index::build(&elf)?;

            let left_out = print_references(
                out,
                &elf,
                &index,
                address,
                address + len,
                limit.unwrap_or(DATA_REFERENCE_LIMIT),
            )?;

            print_left_out(out, 0, left_out)?;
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
    match run(Cli::parse(), &mut io::stdout().lock()) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn output_of(arguments: &[&str]) -> String {
        let own = std::env::current_exe().unwrap();
        let mut line = vec!["vibecord-xref", "--binary", own.to_str().unwrap()];

        line.extend(arguments);

        let mut out = Vec::new();

        run(Cli::try_parse_from(line).unwrap(), &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn what_a_limit_cuts_is_counted() {
        let (shown, left_out) = first_of(0..7, 3);

        let mut line = Vec::new();

        print_left_out(&mut line, left_out, 2).unwrap();
        print_left_out(&mut line, 0, 0).unwrap();

        assert_eq!(shown, [0, 1, 2]);
        assert_eq!(
            String::from_utf8(line).unwrap(),
            "left out: 4 more matches and 2 more data references; --limit shows more\n"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_common_string_ends_with_the_count_and_a_higher_limit_shows_the_rest() {
        let cut = output_of(&["strings", "the"]);
        let last = cut.lines().last().unwrap();
        let left_out: usize = last
            .strip_prefix("left out: ")
            .and_then(|rest| rest.split(' ').next())
            .unwrap()
            .parse()
            .unwrap();

        let all = output_of(&["strings", "the", "--limit", "1000000"]);

        assert_eq!(cut.lines().count(), STRING_LIMIT + 1);
        assert_eq!(all.lines().count(), STRING_LIMIT + left_out);
    }
}
