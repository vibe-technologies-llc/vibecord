use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind};

use crate::elf::{Elf, ElfError};

const WORKERS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Address,
    Branch,
    Memory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reference {
    pub target: u64,
    pub site: u64,
    pub kind: Kind,
}

pub struct Index {
    references: Vec<Reference>,
}

fn scan(elf: &Elf, functions: &[(u64, u64)]) -> Vec<Reference> {
    let mut found = Vec::new();
    let mut instruction = Instruction::default();

    for &(start, end) in functions {
        let Some(code) = elf.bytes(start, (end - start) as usize) else {
            continue;
        };
        let mut decoder = Decoder::with_ip(64, code, start, DecoderOptions::NONE);

        while decoder.can_decode() {
            decoder.decode_out(&mut instruction);

            if instruction.is_ip_rel_memory_operand() {
                found.push(Reference {
                    target: instruction.ip_rel_memory_address(),
                    site: instruction.ip(),
                    kind: if instruction.mnemonic() == Mnemonic::Lea {
                        Kind::Address
                    } else {
                        Kind::Memory
                    },
                });
            }

            if matches!(instruction.mnemonic(), Mnemonic::Call | Mnemonic::Jmp)
                && instruction.op0_kind() == OpKind::NearBranch64
            {
                found.push(Reference {
                    target: instruction.near_branch64(),
                    site: instruction.ip(),
                    kind: Kind::Branch,
                });
            }
        }
    }

    found
}

impl Index {
    pub fn build(elf: &Elf) -> Result<Self, ElfError> {
        let text = elf.section(".text")?;
        let functions: Vec<(u64, u64)> = elf
            .functions
            .iter()
            .copied()
            .filter(|function| function.0 >= text.address && function.1 <= text.address + text.size)
            .collect();

        let chunk = functions.len().div_ceil(WORKERS).max(1);

        let mut references: Vec<Reference> = std::thread::scope(|scope| {
            let workers: Vec<_> = functions
                .chunks(chunk)
                .map(|slice| scope.spawn(move || scan(elf, slice)))
                .collect();

            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap_or_default())
                .collect()
        });

        references.sort_unstable();

        Ok(Self { references })
    }

    pub fn to(&self, start: u64, end: u64) -> &[Reference] {
        let from = self
            .references
            .partition_point(|reference| reference.target < start);
        let to = self
            .references
            .partition_point(|reference| reference.target < end);

        &self.references[from..to]
    }

    pub fn within(&self, start: u64, end: u64) -> Vec<Reference> {
        let mut found: Vec<Reference> = self
            .references
            .iter()
            .filter(|reference| (start..end).contains(&reference.site))
            .copied()
            .collect();

        found.sort_by_key(|reference| reference.site);
        found
    }
}
