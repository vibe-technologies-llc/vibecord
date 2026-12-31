use iced_x86::{
    BlockEncoder, BlockEncoderOptions, Code, Decoder, DecoderOptions, Instruction, InstructionBlock,
};

use crate::patch::{self, ExecBuffer};

pub const ABS_JMP_LEN: usize = 14;
const REL_JMP_LEN: usize = 5;

const PROLOGUE_WINDOW: usize = 32;
const NOP: u8 = 0x90;

const BITNESS: u32 = 64;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HookError {
    #[error(
        "the prologue at {ip:#x} decoded to an invalid instruction before {need} bytes were stolen"
    )]
    InvalidPrologue { ip: u64, need: usize },
    #[error("relocating the stolen prologue from {from:#x} to {to:#x} failed")]
    Relocation { from: u64, to: u64 },
    #[error("allocating executable trampoline memory failed (errno {errno})")]
    Allocate { errno: i32 },
    #[error("changing memory protection at {address:#x} failed (errno {errno})")]
    Protect { address: usize, errno: i32 },
    #[error("flushing instructions at {address:#x} failed (errno {errno})")]
    Flush { address: usize, errno: i32 },
    #[error("the instruction at {ip:#x} is not a `call qword ptr [rip+disp32]`")]
    NotIndirectCall { ip: u64 },
    #[error("the instruction at {ip:#x} is not a `call rel32`")]
    NotDirectCall { ip: u64 },
    #[error("the hook was asked to install at {ip:#x} before its target was resolved")]
    Unresolved { ip: u64 },
    #[error("the Settings callbacks could not be made safe for CFG at {ip:#x}")]
    CallbackTargets { ip: u64 },
    #[error("a pointer slot for the call at {ip:#x} could not be placed within 2 GB of it")]
    SlotOutOfReach { ip: u64 },
}

const INDIRECT_CALL: [u8; 2] = [0xff, 0x15];
const INDIRECT_CALL_LEN: usize = 6;
const DIRECT_CALL: u8 = 0xe8;
const DIRECT_CALL_LEN: usize = 5;

pub fn abs_jmp(target: u64) -> [u8; ABS_JMP_LEN] {
    let mut bytes = [0; ABS_JMP_LEN];

    bytes[0] = 0xff;
    bytes[1] = 0x25;
    bytes[6..].copy_from_slice(&target.to_le_bytes());

    bytes
}

pub fn detour_jmp(from: u64, to: u64) -> Vec<u8> {
    let relative = (to as i64) - (from as i64 + REL_JMP_LEN as i64);

    match i32::try_from(relative) {
        Ok(relative) => {
            let mut bytes = Vec::with_capacity(REL_JMP_LEN);

            bytes.push(0xe9);
            bytes.extend_from_slice(&relative.to_le_bytes());
            bytes
        }

        Err(_) => abs_jmp(to).to_vec(),
    }
}

fn steal(ip: u64, code: &[u8], at_least: usize) -> Result<(usize, Vec<Instruction>), HookError> {
    let mut decoder = Decoder::with_ip(BITNESS, code, ip, DecoderOptions::NONE);
    let mut instructions = Vec::new();
    let mut stolen = 0;

    while stolen < at_least {
        if !decoder.can_decode() {
            return Err(HookError::InvalidPrologue { ip, need: at_least });
        }

        let instruction = decoder.decode();

        if instruction.is_invalid() {
            return Err(HookError::InvalidPrologue { ip, need: at_least });
        }

        stolen += instruction.len();
        instructions.push(instruction);
    }

    Ok((stolen, instructions))
}

fn relocate(instructions: &[Instruction], new_ip: u64) -> Result<Vec<u8>, HookError> {
    let block = InstructionBlock::new(instructions, new_ip);

    BlockEncoder::encode(BITNESS, block, BlockEncoderOptions::NONE)
        .map(|encoded| encoded.code_buffer)
        .map_err(|_| HookError::Relocation {
            from: instructions.first().map_or(0, Instruction::ip),
            to: new_ip,
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trampoline {
    pub stolen_len: usize,
    pub code: Vec<u8>,
}

impl Trampoline {
    pub fn build(target_ip: u64, prologue: &[u8], trampoline_ip: u64) -> Result<Self, HookError> {
        let (stolen_len, mut instructions) = steal(target_ip, prologue, ABS_JMP_LEN)?;

        let resume = target_ip + stolen_len as u64;
        let back = Instruction::with_branch(Code::Jmp_rel32_64, resume).map_err(|_| {
            HookError::Relocation {
                from: target_ip,
                to: resume,
            }
        })?;

        instructions.push(back);

        let code = relocate(&instructions, trampoline_ip)?;

        Ok(Self { stolen_len, code })
    }
}

pub struct InlineHook {
    target: *mut u8,
    original: Vec<u8>,
    trampoline: Option<ExecBuffer>,
}

impl InlineHook {
    pub unsafe fn install(target: *mut u8, detour: *const u8) -> Result<Self, HookError> {
        unsafe { Self::install_with(target, detour, |_| {}) }
    }

    pub unsafe fn install_with(
        target: *mut u8,
        detour: *const u8,
        before_patch: impl FnOnce(*const u8),
    ) -> Result<Self, HookError> {
        let target_ip = target as u64;
        let prologue = unsafe { patch::read_prologue(target, PROLOGUE_WINDOW) };

        let probe = Trampoline::build(target_ip, prologue, target_ip)?;
        let mut trampoline = ExecBuffer::reserve_near(target as usize, probe.code.len())?;

        let built = Trampoline::build(target_ip, prologue, trampoline.as_ptr() as u64)?;

        trampoline.seal(&built.code)?;

        let stolen_len = built.stolen_len;
        let original = prologue[..stolen_len].to_vec();

        before_patch(trampoline.as_ptr());

        let mut patch = detour_jmp(target_ip, detour as u64);

        patch.resize(stolen_len, NOP);
        unsafe { patch::overwrite(target, &patch)? };

        Ok(Self {
            target,
            original,
            trampoline: Some(trampoline),
        })
    }

    pub unsafe fn redirect_call(site: *mut u8, detour: *const u8) -> Result<Self, HookError> {
        let ip = site as u64;
        let original = unsafe { patch::read_prologue(site, INDIRECT_CALL_LEN) }.to_vec();

        if original[..2] != INDIRECT_CALL {
            return Err(HookError::NotIndirectCall { ip });
        }

        let mut slot = ExecBuffer::reserve_near(site as usize, 8)?;

        slot.seal(&(detour as u64).to_le_bytes())?;

        let next = site as i64 + INDIRECT_CALL_LEN as i64;
        let displacement = i32::try_from(slot.as_ptr() as i64 - next)
            .map_err(|_| HookError::SlotOutOfReach { ip })?;

        unsafe { patch::overwrite(site.add(2), &displacement.to_le_bytes())? };

        Ok(Self {
            target: site,
            original,
            trampoline: Some(slot),
        })
    }

    pub unsafe fn redirect_direct_call(
        site: *mut u8,
        detour: *const u8,
    ) -> Result<Self, HookError> {
        let ip = site as u64;
        let original = unsafe { patch::read_prologue(site, DIRECT_CALL_LEN) }.to_vec();

        if original[0] != DIRECT_CALL {
            return Err(HookError::NotDirectCall { ip });
        }

        let mut stub = ExecBuffer::reserve_near(site as usize, ABS_JMP_LEN)?;

        stub.seal(&abs_jmp(detour as u64))?;

        let next = site as i64 + DIRECT_CALL_LEN as i64;
        let displacement = i32::try_from(stub.as_ptr() as i64 - next)
            .map_err(|_| HookError::SlotOutOfReach { ip })?;

        unsafe { patch::overwrite(site.add(1), &displacement.to_le_bytes())? };

        Ok(Self {
            target: site,
            original,
            trampoline: Some(stub),
        })
    }

    pub unsafe fn keep_data(target: *mut u8, len: usize) -> Result<Self, HookError> {
        let original = unsafe { patch::read_prologue(target, len) }.to_vec();

        unsafe { patch::make_data_writable(target, len)? };

        Ok(Self {
            target,
            original,
            trampoline: None,
        })
    }

    pub fn original(&self) -> *const u8 {
        self.trampoline
            .as_ref()
            .map_or(std::ptr::null(), ExecBuffer::as_ptr)
    }
}

impl Drop for InlineHook {
    fn drop(&mut self) {
        if self.trampoline.is_some() {
            let _ = unsafe { patch::restore(self.target, &self.original) };
        } else {
            unsafe { patch::write_data(self.target, &self.original) };
        }
    }
}

unsafe impl Send for InlineHook {}

#[cfg(test)]
mod tests {
    use super::*;

    fn target_of_rip_lea(code: &[u8], ip: u64) -> u64 {
        let mut decoder = Decoder::with_ip(BITNESS, code, ip, DecoderOptions::NONE);

        let instruction = decoder.decode();

        instruction.memory_displacement64()
    }

    #[test]
    fn abs_jmp_is_an_indirect_jump_through_the_trailing_pointer() {
        let bytes = abs_jmp(0x1122_3344_5566_7788);

        assert_eq!(&bytes[..6], &[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(&bytes[6..], &0x1122_3344_5566_7788u64.to_le_bytes());

        let mut decoder = Decoder::with_ip(BITNESS, &bytes, 0x4000, DecoderOptions::NONE);

        let jump = decoder.decode();

        assert_eq!(jump.memory_displacement64(), 0x4006);
    }

    #[test]
    fn relocation_preserves_a_rip_relative_target() {
        let prologue = [
            0x48, 0x8d, 0x05, 0x10, 0x00, 0x00, 0x00, 0x55, 0x48, 0x89, 0xe5, 0x90, 0x90, 0x90,
        ];
        let target_ip = 0x10_0000;
        let trampoline_ip = 0x20_0000;

        let original_target = target_of_rip_lea(&prologue, target_ip);
        let trampoline = Trampoline::build(target_ip, &prologue, trampoline_ip).unwrap();

        assert_eq!(original_target, target_ip + 7 + 0x10);
        assert!(trampoline.stolen_len >= ABS_JMP_LEN);
        assert_eq!(
            target_of_rip_lea(&trampoline.code, trampoline_ip),
            original_target
        );
        assert_eq!(
            back_edge_target(&trampoline.code, trampoline_ip),
            target_ip + trampoline.stolen_len as u64
        );
    }

    fn back_edge_target(code: &[u8], ip: u64) -> u64 {
        let mut decoder = Decoder::with_ip(BITNESS, code, ip, DecoderOptions::NONE);

        let mut last = decoder.decode();

        while decoder.can_decode() {
            last = decoder.decode();
        }

        last.near_branch_target()
    }

    #[test]
    fn detour_jmp_is_direct_when_near_and_absolute_when_far() {
        assert_eq!(
            detour_jmp(0x1000, 0x1020),
            vec![0xe9, 0x1b, 0x00, 0x00, 0x00]
        );

        let far = detour_jmp(0x1000, 0x1_0000_0000);

        assert_eq!(far.len(), ABS_JMP_LEN);
        assert_eq!(&far[..2], &[0xff, 0x25]);
    }

    #[test]
    fn invalid_prologue_is_rejected() {
        assert_eq!(
            Trampoline::build(0x1000, &[0x90, 0x90], 0x2000),
            Err(HookError::InvalidPrologue {
                ip: 0x1000,
                need: ABS_JMP_LEN
            })
        );
    }

    #[cfg(all(target_arch = "x86_64", any(target_os = "linux", windows)))]
    mod live {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::*;

        static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);

        #[inline(never)]
        extern "C" fn sample_target(x: i32) -> i32 {
            let a = std::hint::black_box(x).wrapping_mul(3);
            let b = std::hint::black_box(a).wrapping_add(7);

            std::hint::black_box(b) ^ 0x55
        }

        extern "C" fn sample_detour(x: i32) -> i32 {
            let original: extern "C" fn(i32) -> i32 =
                unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::Relaxed)) };

            original(x) + 100
        }

        #[test]
        fn install_intercepts_a_live_function_and_drop_restores_it() {
            let expected = sample_target(5);

            let hook = unsafe {
                InlineHook::install(
                    sample_target as *const () as *mut u8,
                    sample_detour as *const () as *const u8,
                )
            }
            .unwrap();

            TRAMPOLINE.store(hook.original() as usize, Ordering::Relaxed);

            assert_eq!(sample_target(5), expected + 100);
            assert_eq!(sample_target(9), sample_target_reference(9) + 100);

            drop(hook);

            assert_eq!(sample_target(5), expected);
        }

        fn sample_target_reference(x: i32) -> i32 {
            x.wrapping_mul(3).wrapping_add(7) ^ 0x55
        }
    }
}
