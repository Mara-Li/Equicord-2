use std::sync::OnceLock;

use iced_x86::{Instruction, InstructionInfoFactory, Mnemonic, OpAccess, Register};

use super::locate::{functions_referencing, x86_code};
use crate::api::settings_model;
use crate::utils::image::Image;

const ENABLED: &str = "plugins.BiggerThreadNames.enabled";
const SIZE: &str = "plugins.BiggerThreadNames.size";

// Length of `setb al` plus `lea reg, [rax+rax*2+style]`.
const LENGTH: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Target {
    site: usize,
    channel: u8,
    thread: u8,
    /// `xchg eax, reg`, which moves the style where the row reads it.
    exchange: u8,
}

impl Target {
    // The carry flag is still set for a channel here, as `setb` was about to read it.
    // Each style gets its own byte, so a later change of size writes one byte only.
    fn code(&self, thread: u8) -> [u8; LENGTH] {
        // mov al, thread. jae +2. mov al, channel. xchg eax, reg.
        [0xB0, thread, 0x73, 0x02, 0xB0, self.channel, self.exchange]
    }
}

static TARGET: OnceLock<Target> = OnceLock::new();

// Phoenix's own text styles, all of medium weight like the names of channels.
fn style(size: u64) -> Option<u8> {
    match size {
        16 => Some(19),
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

// The row turns "is a channel" into 0 or 1, and that into the style of its name.
fn style_choice(code: &[Instruction]) -> Vec<Target> {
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
                || choose.next_ip() - is_channel.ip() != LENGTH as u64
                || !chosen.is_gpr32()
                || !(1..8).contains(&register)
                || choose.memory_base() != Register::RAX
                || choose.memory_index() != Register::RAX
                || store.mnemonic() != Mnemonic::Mov
                || store.op1_register().full_register32() != chosen
                || store.op1_register().size() != 2
                || !overwrites_rax(&code[index + 3..])
            {
                return None;
            }
            let thread = u8::try_from(choose.memory_displacement64()).ok()?;
            Some(Target {
                site: is_channel.ip() as usize,
                channel: thread.checked_add(1 + choose.memory_index_scale() as u8)?,
                thread,
                exchange: 0x90 + register as u8,
            })
        })
        .collect()
}

fn locate(image: &Image) -> Result<Target, String> {
    if image.arm64 {
        return Err("not supported on arm64".to_owned());
    }
    let found: Vec<_> = functions_referencing(image, b"sidebar-channel")
        .into_iter()
        .filter_map(|function| image.function_bounds(function))
        .flat_map(|(start, end)| style_choice(&x86_code(image, start, end)))
        .collect();
    let [target] = found[..] else {
        return Err(format!("style of the name not unique ({} matches)", found.len()));
    };
    Ok(target)
}

fn wanted(target: &Target) -> u8 {
    if !settings_model::get_or(ENABLED, false) {
        return target.thread;
    }
    settings_model::value(SIZE)
        .and_then(|size| style(size.as_f64()? as u64))
        .unwrap_or(target.channel)
}

fn changed(path: &str) {
    if !matches!(path, ENABLED | SIZE) {
        return;
    }
    let Some(target) = TARGET.get() else { return };
    // SAFETY: install wrote the code of `Target::code` here, whose second byte is the style of a thread.
    if !unsafe { crate::utils::sys::write_code(target.site + 1, &[wanted(target)]) } {
        return crate::log("BiggerThreadNames: could not change the size");
    }
    crate::plugin_api::surface_classes::redraw();
}

pub fn install(image: &Image) -> String {
    let target = match locate(image) {
        Ok(target) => target,
        Err(error) => return format!("BiggerThreadNames: {error}"),
    };
    // Written even with the plugin off, when it does what Phoenix's own code did. Later changes are
    // then a single byte, which is safe while Phoenix draws.
    // SAFETY: the new code is as long as the two instructions matched, and leaves the same registers in use.
    if !unsafe { crate::utils::sys::write_code(target.site, &target.code(wanted(&target))) } {
        return "BiggerThreadNames: could not write the patch".to_owned();
    }
    let _ = TARGET.set(target);
    settings_model::on_change(changed);
    format!("BiggerThreadNames: patched at {:#x}", target.site - image.base)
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
    fn reads_both_styles() {
        // mov rax, [rbp+8].
        let row = [&ROW[..], &[0x48, 0x8B, 0x45, 0x08]].concat();
        let [target] = style_choice(&decode(&row))[..] else {
            panic!("not found");
        };
        assert_eq!((target.site, target.channel, target.thread), (0x1000, 19, 16));
        assert_eq!(target.code(22), [0xB0, 22, 0x73, 0x02, 0xB0, 19, 0x93]);
    }

    #[test]
    fn refuses_a_row_that_reads_rax_again() {
        // mov ecx, eax.
        let row = [&ROW[..], &[0x89, 0xC1]].concat();
        assert_eq!(style_choice(&decode(&row)), []);
    }

    #[test]
    fn locates_the_style_of_the_name() {
        let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
            return;
        };
        let target = locate(&image).expect("style of the name");
        assert_eq!((target.channel, target.thread), (19, 16));
    }
}
