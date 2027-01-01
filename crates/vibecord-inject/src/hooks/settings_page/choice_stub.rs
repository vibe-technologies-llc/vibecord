use iced_x86::Register;

use crate::hooks::asm::gpr;

const CALLER_SAVED: [Register; 9] = [
    Register::RAX,
    Register::RCX,
    Register::RDX,
    Register::RSI,
    Register::RDI,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
];
const WIDE_REGISTERS: u8 = 16;
const WIDE_LEN: u32 = 16;
const WIDE_AT: u32 = 0x50;
const SAVED_LEN: u32 = WIDE_AT + WIDE_REGISTERS as u32 * WIDE_LEN;
pub const MOST_STUB_BYTES: usize = 0x300;

const LOAD: &[u8] = &[0x8b];
const STORE: &[u8] = &[0x89];
const LOAD_BYTE: &[u8] = &[0x0f, 0xb6];
const LOAD_WIDE: &[u8] = &[0x0f, 0x10];
const STORE_WIDE: &[u8] = &[0x0f, 0x11];
const JUMP_THROUGH: &[u8] = &[0xff];
const JUMP_THROUGH_FIELD: u8 = 4;

const WIDE_OPERAND: u8 = 0x48;
const PLAIN_OPERAND: u8 = 0x40;
const STACK_POINTER: u8 = 4;

const TAKE_STACK: [u8; 3] = [0x48, 0x81, 0xec];
const GIVE_STACK: [u8; 3] = [0x48, 0x81, 0xc4];
const CALL_RAX: [u8; 2] = [0xff, 0xd0];
const JUMP_RAX: [u8; 2] = [0xff, 0xe0];
const PUSH_RAX: [u8; 1] = [0x50];
const TEST_EAX: [u8; 2] = [0x85, 0xc0];
const CHOICE_TO_ECX: [u8; 2] = [0x89, 0xc1];
const SKIP_IF_ZERO: [u8; 2] = [0x0f, 0x84];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Register(Register),
    Stack(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageByte {
    pub base: Register,
    pub at: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct ChoiceStub {
    pub page: PageByte,
    pub overwritten: Register,
    pub out: Place,
    pub window: Place,
    pub cx: Place,
    pub drawn: usize,
    pub choose: usize,
    pub draw: usize,
    pub phoenix: usize,
}

fn with_memory(operand: u8, opcode: &[u8], field: u8, base: u8, displacement: u32) -> Vec<u8> {
    let rex = operand | (field >> 3) << 2 | base >> 3;
    let mut code = vec![rex];

    code.extend(opcode);
    code.push(0x80 | (field & 7) << 3 | base & 7);

    if base & 7 == STACK_POINTER {
        code.push(0x24);
    }

    code.extend(displacement.to_le_bytes());

    code
}

fn constant(register: u8, value: usize) -> Vec<u8> {
    let mut code = vec![WIDE_OPERAND | register >> 3, 0xb8 | register & 7];

    code.extend((value as u64).to_le_bytes());

    code
}

fn move_stack(opcode: [u8; 3]) -> Vec<u8> {
    [&opcode[..], &SAVED_LEN.to_le_bytes()].concat()
}

fn number(register: Register) -> Option<u8> {
    gpr(register).and_then(|index| u8::try_from(index).ok())
}

fn read_place(into: Register, place: Place) -> Option<Vec<u8>> {
    let into = number(into)?;

    Some(match place {
        Place::Stack(at) => with_memory(WIDE_OPERAND, LOAD, into, STACK_POINTER, at),

        Place::Register(from) => {
            let from = number(from)?;

            vec![
                WIDE_OPERAND | (from >> 3) << 2 | into >> 3,
                STORE[0],
                0xc0 | (from & 7) << 3 | into & 7,
            ]
        }
    })
}

fn move_caller_saved(general: &[u8], wide: &[u8]) -> Option<Vec<u8>> {
    let mut code = Vec::new();

    for (index, register) in (0..).zip(CALLER_SAVED) {
        code.extend(with_memory(
            WIDE_OPERAND,
            general,
            number(register)?,
            STACK_POINTER,
            index * size_of::<u64>() as u32,
        ));
    }

    for index in 0..WIDE_REGISTERS {
        let at = WIDE_AT + u32::from(index) * WIDE_LEN;

        code.extend(with_memory(PLAIN_OPERAND, wide, index, STACK_POINTER, at));
    }

    Some(code)
}

impl ChoiceStub {
    fn draws_own_page(&self) -> Option<Vec<u8>> {
        let mut code = CHOICE_TO_ECX.to_vec();

        code.extend(move_stack(GIVE_STACK));
        code.extend(read_place(Register::RDI, self.out)?);
        code.extend(read_place(Register::RSI, self.window)?);
        code.extend(read_place(Register::RDX, self.cx)?);
        code.extend(constant(0, self.drawn));
        code.extend(PUSH_RAX);
        code.extend(constant(0, self.draw));
        code.extend(JUMP_RAX);

        Some(code)
    }

    fn goes_on_to_phoenix(&self) -> Option<Vec<u8>> {
        let overwritten = number(self.overwritten)?;
        let mut code = move_caller_saved(LOAD, LOAD_WIDE)?;

        code.extend(move_stack(GIVE_STACK));
        code.extend(constant(overwritten, self.phoenix));
        code.extend(with_memory(
            PLAIN_OPERAND,
            JUMP_THROUGH,
            JUMP_THROUGH_FIELD,
            overwritten,
            0,
        ));

        Some(code)
    }

    pub fn code(&self) -> Option<Vec<u8>> {
        let own = self.draws_own_page()?;
        let mut code = move_stack(TAKE_STACK);

        code.extend(move_caller_saved(STORE, STORE_WIDE)?);
        code.extend(with_memory(
            PLAIN_OPERAND,
            LOAD_BYTE,
            number(Register::RDI)?,
            number(self.page.base)?,
            self.page.at,
        ));
        code.extend(constant(0, self.choose));
        code.extend(CALL_RAX);
        code.extend(TEST_EAX);
        code.extend(SKIP_IF_ZERO);
        code.extend(u32::try_from(own.len()).ok()?.to_le_bytes());
        code.extend(own);
        code.extend(self.goes_on_to_phoenix()?);

        Some(code)
    }
}

#[cfg(test)]
mod tests {
    use iced_x86::{Instruction, Mnemonic, OpKind};

    use super::*;
    use crate::hooks::asm;

    const DRAWN: usize = 0x1111_2222_3333;
    const CHOOSE: usize = 0x2222_3333_4444;
    const DRAW: usize = 0x3333_4444_5555;
    const PHOENIX: usize = 0x4444_5555_6666;

    fn stub(base: Register, overwritten: Register) -> ChoiceStub {
        ChoiceStub {
            page: PageByte { base, at: 0x3e8 },
            overwritten,
            out: Place::Stack(0x10),
            window: Place::Stack(0x18),
            cx: Place::Register(Register::R13),
            drawn: DRAWN,
            choose: CHOOSE,
            draw: DRAW,
            phoenix: PHOENIX,
        }
    }

    fn read_back(stub: &ChoiceStub) -> Vec<Instruction> {
        let code = stub.code().unwrap();
        let decoded = asm::decode(&code, 0x1000);

        let length: usize = decoded.iter().map(Instruction::len).sum();

        assert_eq!(length, code.len());
        assert!(code.len() <= MOST_STUB_BYTES);

        decoded
    }

    fn constants(code: &[Instruction]) -> Vec<(Register, usize)> {
        code.iter()
            .filter(|instruction| instruction.op1_kind() == OpKind::Immediate64)
            .map(|instruction| {
                (
                    instruction.op0_register(),
                    instruction.immediate64() as usize,
                )
            })
            .collect()
    }

    #[test]
    fn every_register_the_page_may_be_read_through_encodes() {
        for base in [
            Register::RBX,
            Register::RBP,
            Register::R12,
            Register::R13,
            Register::R14,
            Register::R15,
        ] {
            for overwritten in [
                Register::RAX,
                Register::RDX,
                Register::RBX,
                Register::RBP,
                Register::R9,
                Register::R12,
                Register::R13,
            ] {
                let code = read_back(&stub(base, overwritten));
                let page = code
                    .iter()
                    .find(|instruction| instruction.mnemonic() == Mnemonic::Movzx)
                    .unwrap();
                let last = code.last().unwrap();

                assert_eq!(page.op0_register(), Register::EDI);
                assert_eq!(page.memory_base(), base);
                assert_eq!(page.memory_displacement64(), 0x3e8);
                assert_eq!(last.mnemonic(), Mnemonic::Jmp);
                assert_eq!(last.memory_base(), overwritten);
                assert_eq!(last.memory_displacement64(), 0);
                assert_eq!(
                    constants(&code),
                    [
                        (Register::RAX, CHOOSE),
                        (Register::RAX, DRAWN),
                        (Register::RAX, DRAW),
                        (overwritten, PHOENIX),
                    ]
                );
            }
        }
    }

    #[test]
    fn phoenix_gets_back_every_register_the_stub_used() {
        let code = read_back(&stub(Register::R12, Register::RAX));
        let moved = |mnemonic: Mnemonic, stored: bool| -> Vec<(Register, u64)> {
            code.iter()
                .filter(|instruction| instruction.mnemonic() == mnemonic)
                .filter(|instruction| instruction.memory_base() == Register::RSP)
                .filter(|instruction| (instruction.op0_kind() == OpKind::Memory) == stored)
                .map(|instruction| {
                    let operand = u32::from(stored);

                    (
                        instruction.op_register(operand),
                        instruction.memory_displacement64(),
                    )
                })
                .collect()
        };

        let stored = moved(Mnemonic::Mov, true);
        let loaded = moved(Mnemonic::Mov, false);
        let wide_stored = moved(Mnemonic::Movups, true);
        let wide_loaded = moved(Mnemonic::Movups, false);

        assert_eq!(loaded[..2], [(Register::RDI, 0x10), (Register::RSI, 0x18)]);
        assert_eq!(stored.len(), CALLER_SAVED.len());
        assert_eq!(stored, loaded[2..]);
        assert_eq!(wide_stored.len(), usize::from(WIDE_REGISTERS));
        assert_eq!(wide_stored, wide_loaded);
        assert_eq!(SAVED_LEN % 16, 0);
    }
}
