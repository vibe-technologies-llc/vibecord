use iced_x86::Register;

#[cfg(unix)]
pub const ARGUMENT_REGISTERS: &[Register] = &[
    Register::RDI,
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::R8,
    Register::R9,
];

#[cfg(windows)]
pub const ARGUMENT_REGISTERS: &[Register] =
    &[Register::RCX, Register::RDX, Register::R8, Register::R9];

#[cfg(unix)]
pub const PRESERVED_REGISTERS: &[Register] = &[
    Register::RBX,
    Register::RBP,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

#[cfg(windows)]
pub const PRESERVED_REGISTERS: &[Register] = &[
    Register::RBX,
    Register::RBP,
    Register::RDI,
    Register::RSI,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_and_preserved_registers_do_not_overlap() {
        assert!(
            ARGUMENT_REGISTERS
                .iter()
                .all(|register| !PRESERVED_REGISTERS.contains(register))
        );
    }
}
