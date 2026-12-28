use std::collections::BTreeSet;
use std::sync::OnceLock;

use iced_x86::{Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};

use super::locate::{functions_referencing, x86_code};
use crate::api::settings_model;
use crate::utils::image::Image;

const ENABLED: &str = "plugins.BiggerThreadNames.enabled";
const SIZE: &str = "plugins.BiggerThreadNames.size";

// The styles Phoenix gives to the name of a channel and of a thread.
const CHANNEL: u8 = 19;
const THREAD: u8 = 16;

// Length of `setb al` plus `lea reg, [rax+rax*2+style]`.
const FLAGS_LENGTH: usize = 7;

/// How a row turns "is a channel" into the style of its name.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Choice {
    /// `setb al`, `lea reg, [rax+rax*2+16]`. Holds `xchg eax, reg`, which moves the style where the
    /// row reads it.
    Flags { exchange: u8 },
    /// `lea reg, [flag+flag*2]`, `add reg, 16`, with the flag already 0 or 1.
    Register { to: Register, flag: Register },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Target {
    site: usize,
    choice: Choice,
}

impl Target {
    // As long as the code it replaces. Two sizes differ only in constants, never in instructions,
    // so a change of size is safe while Phoenix draws.
    fn code(&self, thread: u8) -> Vec<u8> {
        match self.choice {
            // The carry flag is still set for a channel here, as `setb` was about to read it.
            // mov al, thread. jae +2. mov al, channel. xchg eax, reg.
            Choice::Flags { exchange } => vec![0xB0, thread, 0x73, 0x02, 0xB0, CHANNEL, exchange],
            // imul reg, flag, channel - thread. add reg, thread.
            Choice::Register { to, flag } => {
                let (to, flag) = (to.number() as u8, flag.number() as u8);
                let mut code = Vec::new();
                let rex = 0x40 | (to >> 3) << 2 | flag >> 3;
                if rex != 0x40 {
                    code.push(rex);
                }
                code.extend([0x6B, 0xC0 | (to & 7) << 3 | flag & 7, CHANNEL.wrapping_sub(thread)]);
                if to >= 8 {
                    code.push(0x41);
                }
                code.extend([0x83, 0xC0 | to & 7, thread]);
                code
            }
        }
    }
}

static TARGETS: OnceLock<Vec<Target>> = OnceLock::new();

// Phoenix's own text styles, all of medium weight like the names of channels.
fn style(size: u64) -> Option<u8> {
    match size {
        16 => Some(CHANNEL),
        18 => Some(4),
        20 => Some(22),
        24 => Some(8),
        _ => None,
    }
}

// The first use of rax has to overwrite it, the patch leaves something else in there.
fn overwrites_rax(code: &[Instruction]) -> bool {
    let mut info = InstructionInfoFactory::new();
    code.iter()
        .find_map(|ins| {
            let used: Vec<_> = info
                .info(ins)
                .used_registers()
                .iter()
                .filter(|used| used.register().full_register() == Register::RAX)
                .map(|used| used.access())
                .collect();
            (!used.is_empty()).then(|| used.iter().all(|&access| access == OpAccess::Write))
        })
        .unwrap_or(false)
}

fn flags_choice(code: &[Instruction]) -> Vec<Target> {
    code.windows(3)
        .enumerate()
        .filter_map(|(index, window)| {
            let [is_channel, choose, store] = window else {
                return None;
            };
            let chosen = choose.op0_register();
            let register = chosen.number();
            if is_channel.mnemonic() != Mnemonic::Setb
                || is_channel.op0_register() != Register::AL
                || choose.mnemonic() != Mnemonic::Lea
                || choose.next_ip() - is_channel.ip() != FLAGS_LENGTH as u64
                || !chosen.is_gpr32()
                || !(1..8).contains(&register)
                || choose.memory_base() != Register::RAX
                || choose.memory_index() != Register::RAX
                || choose.memory_index_scale() != 2
                || choose.memory_displacement64() != u64::from(THREAD)
                || store.mnemonic() != Mnemonic::Mov
                || store.op1_register().full_register32() != chosen
                || store.op1_register().size() != 2
                || !overwrites_rax(&code[index + 3..])
            {
                return None;
            }
            Some(Target {
                site: is_channel.ip() as usize,
                choice: Choice::Flags {
                    exchange: 0x90 + register as u8,
                },
            })
        })
        .collect()
}

fn register_choice(code: &[Instruction]) -> Vec<Target> {
    code.windows(2)
        .filter_map(|window| {
            let [triple, add] = window else {
                return None;
            };
            let to = triple.op0_register();
            let flag = triple.memory_index();
            if triple.mnemonic() != Mnemonic::Lea
                || !to.is_gpr32()
                || !flag.is_gpr64()
                || triple.memory_base() != flag
                || triple.memory_index_scale() != 2
                || triple.memory_displ_size() != 0
                || add.mnemonic() != Mnemonic::Add
                || add.op0_register() != to
                || add.op1_kind() != OpKind::Immediate8to32
                || add.immediate8() != THREAD
            {
                return None;
            }
            let target = Target {
                site: triple.ip() as usize,
                choice: Choice::Register { to, flag },
            };
            (target.code(THREAD).len() as u64 == add.next_ip() - triple.ip()).then_some(target)
        })
        .collect()
}

// Phoenix has two channel lists, each with its own row. The newer one also measures the name before
// it builds the row, to know if it is cut.
fn locate(image: &Image) -> Result<Vec<Target>, String> {
    if image.arm64 {
        return Err("not supported on arm64".to_owned());
    }
    let choices = |functions: &BTreeSet<usize>, find: fn(&[Instruction]) -> Vec<Target>| -> Vec<Target> {
        functions
            .iter()
            .filter_map(|&function| image.function_bounds(function))
            .flat_map(|(start, end)| find(&x86_code(image, start, end)))
            .collect()
    };
    let rows = functions_referencing(image, b"sidebar-channel");
    let new = choices(&rows, register_choice);
    let [new] = new[..] else {
        return Err(format!("style of the name not unique ({} matches)", new.len()));
    };
    let measures: BTreeSet<usize> = image
        .function_start(new.site)
        .map(|row| image.callers(row))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|call| image.function_start(call))
        .collect();
    let mut targets = vec![new];
    targets.extend(choices(&measures, register_choice));
    targets.extend(choices(&rows, flags_choice));
    Ok(targets)
}

fn wanted() -> u8 {
    if !settings_model::get_or(ENABLED, false) {
        return THREAD;
    }
    settings_model::value(SIZE)
        .and_then(|size| style(size.as_f64()? as u64))
        .unwrap_or(CHANNEL)
}

fn write(targets: &[Target]) -> bool {
    let thread = wanted();
    // SAFETY: `locate` matched the instructions at each site, `Target::code` is as long as them and
    // leaves the same registers in use.
    targets
        .iter()
        .all(|target| unsafe { crate::utils::sys::write_code(target.site, &target.code(thread)) })
}

fn changed(path: &str) {
    if !matches!(path, ENABLED | SIZE) {
        return;
    }
    let Some(targets) = TARGETS.get() else { return };
    if !write(targets) {
        return crate::log("BiggerThreadNames: could not change the size");
    }
    crate::log(&format!("BiggerThreadNames: threads use text style {}", wanted()));
    crate::plugin_api::surface_classes::redraw();
}

pub fn install(image: &Image) -> String {
    let targets = match locate(image) {
        Ok(targets) => targets,
        Err(error) => return format!("BiggerThreadNames: {error}"),
    };
    // Written even with the plugin off, when it does what Phoenix's own code did, so that later
    // changes only touch constants.
    if !write(&targets) {
        return "BiggerThreadNames: could not write the patch".to_owned();
    }
    let sites: Vec<_> = targets
        .iter()
        .map(|target| format!("{:#x}", target.site - image.base))
        .collect();
    let _ = TARGETS.set(targets);
    settings_model::on_change(changed);
    format!(
        "BiggerThreadNames: patched at {}, threads use text style {}",
        sites.join(", "),
        wanted()
    )
}

#[cfg(test)]
mod tests {
    use iced_x86::{Decoder, DecoderOptions};

    use super::*;

    fn decode(bytes: &[u8]) -> Vec<Instruction> {
        Decoder::with_ip(64, bytes, 0x1000, DecoderOptions::NONE)
            .into_iter()
            .collect()
    }

    // setb al. lea ebx, [rax+rax*2+0x10]. mov [rdi+0x2a4], bx.
    const ROW: [u8; 14] = [
        0x0F, 0x92, 0xC0, 0x8D, 0x5C, 0x40, 0x10, 0x66, 0x89, 0x9F, 0xA4, 0x02, 0, 0,
    ];

    #[test]
    fn replaces_the_choice_made_from_flags() {
        // mov rax, [rbp+8].
        let row = [&ROW[..], &[0x48, 0x8B, 0x45, 0x08]].concat();
        let [target] = flags_choice(&decode(&row))[..] else {
            panic!("not found");
        };
        assert_eq!(target.site, 0x1000);
        assert_eq!(target.code(22), [0xB0, 22, 0x73, 0x02, 0xB0, 19, 0x93]);
    }

    #[test]
    fn refuses_a_row_that_reads_rax_again() {
        // mov ecx, eax.
        let row = [&ROW[..], &[0x89, 0xC1]].concat();
        assert_eq!(flags_choice(&decode(&row)), []);
    }

    #[test]
    fn replaces_the_choice_made_from_a_register() {
        // lea r8d, [r14+r14*2]. add r8d, 0x10.
        let high = [0x47, 0x8D, 0x04, 0x76, 0x41, 0x83, 0xC0, 0x10];
        // lea eax, [rax+rax*2]. add eax, 0x10.
        let low = [0x8D, 0x04, 0x40, 0x83, 0xC0, 0x10];
        for (code, to, flag) in [
            (&high[..], Register::R8D, Register::R14D),
            (&low[..], Register::EAX, Register::EAX),
        ] {
            let [target] = register_choice(&decode(code))[..] else {
                panic!("not found");
            };
            for thread in [16, 19, 4, 22, 8] {
                let new = target.code(thread);
                assert_eq!(new.len(), code.len());
                let [imul, add] = decode(&new)[..] else {
                    panic!("not two instructions");
                };
                assert_eq!((imul.mnemonic(), add.mnemonic()), (Mnemonic::Imul, Mnemonic::Add));
                assert_eq!((imul.op0_register(), imul.op1_register()), (to, flag));
                assert_eq!(add.op0_register(), to);
                let style = |flag: i32| flag * imul.immediate8to32() + add.immediate8to32();
                assert_eq!((style(0), style(1)), (i32::from(thread), 19));
            }
        }
    }

    #[test]
    fn locates_every_choice() {
        let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
            return;
        };
        let targets = locate(&image).expect("style of the name");
        let sites: Vec<_> = targets.iter().map(|target| target.site - image.base).collect();
        println!("{sites:x?}");
        assert_eq!(targets.len(), 3);
    }
}
