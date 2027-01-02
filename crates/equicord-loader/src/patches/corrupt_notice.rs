// Our load-config patch breaks Discord.exe's Authenticode signature. Phoenix's elevated
// DiscordSystemHelper service runs WinVerifyTrust on the exe out of process, where the krisp
// copy-on-write spoof cannot reach, and reports the failure back over its pipe. The main
// process then raises the CORRUPT_INSTALLATION status notice. That raise is the one notice kind
// built by a dedicated factory, reached from a single jump-table arm of the notice dispatcher;
// we detour the dispatcher and emit the binary's own "no notice" result for that kind.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use super::locate::functions_referencing;
use crate::utils::hook::Hook;
use crate::utils::image::Image;
use crate::utils::ops::{self, Op, Target};

static TRAMP: AtomicUsize = AtomicUsize::new(0);
static CORRUPT_KIND: AtomicU8 = AtomicU8::new(0);

// rcx is the notice out pointer and r8b the StatusNoticeKind. For the corrupt kind we write the
// None marker (first qword zero) and return the out pointer, exactly as the dispatcher's own
// suppressed arms do; every other kind falls through to the original.
#[cfg(all(windows, target_arch = "x86_64"))]
#[unsafe(naked)]
unsafe extern "C" fn entry() {
    core::arch::naked_asm!(
        "cmp r8b, byte ptr [rip + {kind}]",
        "jne 2f",
        "mov qword ptr [rcx], 0",
        "mov rax, rcx",
        "ret",
        "2:",
        "jmp qword ptr [rip + {tramp}]",
        kind = sym CORRUPT_KIND,
        tramp = sym TRAMP,
    )
}

pub fn locate(image: &Image) -> Result<(usize, u8), String> {
    let refs = functions_referencing(image, b"NOTICE_CORRUPT_INSTALLATION");
    let [factory] = refs.iter().copied().collect::<Vec<_>>()[..] else {
        return Err(format!("corrupt-notice builder not unique ({} refs)", refs.len()));
    };
    let mut callers: Vec<usize> = image
        .callers(factory)
        .into_iter()
        .filter_map(|site| image.function_start(site))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    let [dispatcher] = callers[..] else {
        return Err(format!(
            "corrupt-notice dispatcher not unique ({} callers)",
            callers.len()
        ));
    };
    let (start, end) = image.function_bounds(dispatcher).ok_or("dispatcher has no bounds")?;
    let code = ops::code(image, start, end);
    let call = code
        .iter()
        .find(|insn| matches!(insn.op, Op::Call(Target::Direct(target)) if target == factory))
        .map(|insn| insn.at)
        .ok_or("dispatcher does not call the builder")?;
    let kind = corrupt_kind(image, &code, start, end, call)?;
    Ok((dispatcher, kind))
}

// The dispatcher switches on the kind through a `jmp reg` fed by a table of i32 offsets from the
// table base. The arm that reaches the factory call is the corrupt kind; we read the index rather
// than trust a fixed discriminant.
fn corrupt_kind(image: &Image, code: &[ops::Insn], start: usize, end: usize, call: usize) -> Result<u8, String> {
    let arm = |base: usize, index: usize| -> Option<usize> {
        let bytes = image.read(base + 4 * index, 4)?;
        Some(base.wrapping_add(i32::from_le_bytes(bytes.try_into().ok()?) as usize))
    };
    let jump = code
        .iter()
        .position(|insn| matches!(insn.op, Op::Jump(Target::Register(_))))
        .ok_or("no table dispatch in the dispatcher")?;
    let base = code[..jump]
        .iter()
        .rev()
        .filter_map(|insn| match insn.op {
            Op::Address { target, .. } => Some(target),
            _ => None,
        })
        .find(|&base| arm(base, 0).is_some_and(|target| (start..end).contains(&target)))
        .ok_or("no jump table before the dispatch")?;
    let mut arms = Vec::new();
    while arms.len() < 256 {
        let Some(target) = arm(base, arms.len()).filter(|target| (start..end).contains(target)) else {
            break;
        };
        arms.push(target);
    }
    let map: HashMap<usize, &ops::Insn> = code.iter().map(|insn| (insn.at, insn)).collect();
    let corrupt: Vec<u8> = arms
        .iter()
        .enumerate()
        .filter(|&(_, &target)| reaches(&map, start, end, target, call))
        .map(|(kind, _)| kind as u8)
        .collect();
    let [kind] = corrupt[..] else {
        return Err(format!(
            "corrupt arm not unique ({} of {} arms reach the builder)",
            corrupt.len(),
            arms.len()
        ));
    };
    Ok(kind)
}

fn reaches(map: &HashMap<usize, &ops::Insn>, start: usize, end: usize, from: usize, target: usize) -> bool {
    let mut seen = HashSet::new();
    let mut stack = vec![from];
    while let Some(at) = stack.pop() {
        if at == target {
            return true;
        }
        if !(start..end).contains(&at) || !seen.insert(at) {
            continue;
        }
        let Some(insn) = map.get(&at) else { continue };
        match insn.op {
            Op::Return | Op::Trap => {}
            Op::Jump(Target::Direct(next)) => stack.push(next),
            Op::Jump(_) => {}
            Op::Branch(next) => {
                stack.push(next);
                stack.push(insn.next());
            }
            _ => stack.push(insn.next()),
        }
    }
    false
}

pub fn install(image: &Image) -> String {
    let patched = std::env::current_exe()
        .ok()
        .and_then(|exe| super::repatch::load_config::load_flags(&exe))
        .is_some_and(|flags| flags.value.allows_app_dir());
    if !patched {
        return "corrupt notice: host signature intact, no suppression needed".to_owned();
    }
    let (target, kind) = match locate(image) {
        Ok(found) => found,
        Err(err) => return format!("corrupt notice: {err}"),
    };
    CORRUPT_KIND.store(kind, Ordering::Release);
    // SAFETY: the target starts the notice dispatcher found above. The naked detour reads the kind
    // in r8b and forwards every other register and stack argument through the trampoline unchanged.
    match unsafe { Hook::install(target, entry as *const () as usize, &TRAMP) } {
        Ok(_) => format!(
            "corrupt notice: CORRUPT_INSTALLATION (kind {kind}) suppressed at {:#x}",
            target - image.base
        ),
        Err(err) => format!("corrupt notice: hook failed: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::pins::{Address, Index, Pins};

    #[test]
    fn locates_the_corrupt_installation_notice() {
        let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
            return;
        };
        let found = locate(&image)
            .inspect_err(|err| println!("EQUICORD_TEST_PE: {err}"))
            .ok();
        let mut pins = Pins::open(&image, "corrupt_notice");
        pins.pin("dispatcher", found.map(|(target, _)| Address(target - image.base)));
        pins.pin("corrupt_kind", found.map(|(_, kind)| Index(kind as usize)));
    }
}
