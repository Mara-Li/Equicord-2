use std::ops::ControlFlow;
use std::sync::OnceLock;

use crate::api::settings_model;
use crate::utils::arm64::{self, Ins};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Bounded, Callees, Image, Slots};
use crate::utils::ops::{Cond, Op, Target};

const ENABLED: &str = "plugins.NoPendingCount.enabled";
const SETTINGS: [&str; 3] = [
    "plugins.NoPendingCount.hideFriendRequestsCount",
    "plugins.NoPendingCount.hideMessageRequestsCount",
    "plugins.NoPendingCount.hidePremiumOffersCount",
];

const IF_ZERO: [u8; 2] = [0x0f, 0x84];
const ALWAYS: [u8; 2] = [0x90, 0xe9];
static SITES: OnceLock<[Site; 3]> = OnceLock::new();

struct Site {
    at: usize,
    original: Vec<u8>,
    hidden: Vec<u8>,
}

fn locate(image: &Image, format: usize) -> Option<[Site; 3]> {
    let mut sites = Vec::new();
    for label in [
        b"dm-friends-link".as_slice(),
        b"dm-message-requests-link",
        b"dm-nitro-link",
    ] {
        let references: Vec<_> = image
            .find(label)
            .into_iter()
            .flat_map(|at| image.lea_refs(at))
            .collect();
        let [load] = references[..] else { return None };
        let start = image.function_start(load)?;
        let mut matches = Vec::new();
        for (site, row) in image.branches(start, load, Callees::CALLS) {
            let Some((entry, end)) = image.function_bounds(row) else {
                continue;
            };
            if entry != row {
                continue;
            }
            let mut guard = None;
            let found = flow::walk(image, row, end, |insn, state| {
                if let Op::Branch(skip) = insn.op
                    && let Some(test) = state.test(insn)
                    && test.cond == Cond::Equal
                    && test.rhs == Value::Constant(0)
                    && test.size == 4
                    && !test.and
                    && skip > insn.at
                    && skip <= end
                    && matches!(
                        test.lhs,
                        Value::Loaded {
                            from: Holder::Argument(0),
                            size: 4,
                            ..
                        }
                    )
                    && insn.len == if image.arm64 { 4 } else { 6 }
                {
                    guard = Some((insn.at, skip, test.lhs));
                }
                let Some((check, skip, count)) = guard else {
                    return ControlFlow::Continue(());
                };
                if insn.at >= skip
                    || !matches!(insn.op, Op::Call(_))
                    || state.argument(if image.arm64 { 1 } else { 2 }) != count
                {
                    return ControlFlow::Continue(());
                }
                let badge = match insn.op {
                    Op::Call(Target::Direct(target)) => Some(target),
                    Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InImage),
                    _ => None,
                };
                if let Some(badge) = badge
                    && image
                        .callees(badge, Callees::CALLS)
                        .into_iter()
                        .any(|render| image.callees(render, Callees::CALLS).contains(&format))
                {
                    return ControlFlow::Break((check, skip));
                }
                ControlFlow::Continue(())
            });
            if let Some((check, skip)) = found
                && let Bounded::Within(calls) = image.callers_within(row, 1)
                && calls == [site]
            {
                matches.push((check, skip));
            }
        }
        let [(at, skip)] = matches[..] else { return None };
        if sites.iter().any(|site: &Site| site.at == at) {
            return None;
        }
        let (original, hidden) = if image.arm64 {
            let word = image.read_uint(at, 4)? as u32;
            if !matches!(arm64::decode(word, at), Ins::Cbz { nonzero: false, target, .. } if target == skip) {
                return None;
            }
            (
                word.to_le_bytes().to_vec(),
                arm64::encode_b(at, skip)?.to_le_bytes().to_vec(),
            )
        } else {
            if image.read(at, 2)? != IF_ZERO {
                return None;
            }
            (IF_ZERO.to_vec(), ALWAYS.to_vec())
        };
        sites.push(Site { at, original, hidden });
    }
    sites.try_into().ok()
}

fn apply() {
    let Some(sites) = SITES.get() else { return };
    let enabled = settings_model::get_or(ENABLED, false);
    for (site, key) in sites.iter().zip(SETTINGS) {
        let hide = enabled && settings_model::get_or(key, true);
        let bytes = if hide { &site.hidden } else { &site.original };
        // SAFETY: both encodings reach the verified zero-count path without moving the next instruction.
        if !unsafe { crate::utils::sys::write_code(site.at, bytes) } {
            crate::log(&format!("NoPendingCount: could not update {key}"));
        }
    }
}

pub fn install(image: &Image, format: usize) -> String {
    let Some(sites) = locate(image, format) else {
        return "request badge branches not found".into();
    };
    let _ = SITES.set(sites);
    settings_model::on_change(|key| {
        if key == ENABLED || SETTINGS.contains(&key) {
            apply();
        }
    });
    if settings_model::get_or(ENABLED, false) {
        apply();
    }
    "request badges ready".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::pins::Pins;

    #[test]
    fn locates_request_badges() {
        for var in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(var) else {
                continue;
            };
            let format = crate::plugin_api::server_list::badge_text(&image).unwrap();
            let sites = locate(&image, format).unwrap_or_else(|| panic!("{var}: missing request badge branches"));
            let mut pins = Pins::open(&image, "no_pending_count");
            for (patch, key) in sites
                .iter()
                .zip(["friend_requests", "message_requests", "premium_offers"])
            {
                let site = patch.at;
                pins.address(key, site);
                assert_eq!(image.read(site, patch.original.len()).unwrap(), patch.original);
                if image.arm64 {
                    let Ins::Cbz {
                        target, nonzero: false, ..
                    } = arm64::decode(image.read_uint(site, 4).unwrap() as u32, site)
                    else {
                        panic!()
                    };
                    let jump = u32::from_le_bytes(patch.hidden.as_slice().try_into().unwrap());
                    assert_eq!(arm64::decode(jump, site), Ins::B(target));
                    continue;
                }
                use iced_x86::{Code, Decoder, DecoderOptions};
                let mut bytes = image.read(site, 6).unwrap().to_vec();
                let original = Decoder::with_ip(64, &bytes, site as u64, DecoderOptions::NONE).decode();
                assert_eq!(original.code(), Code::Je_rel32_64);
                bytes[..2].copy_from_slice(&patch.hidden);
                let mut patched = Decoder::with_ip(64, &bytes, site as u64, DecoderOptions::NONE);
                assert_eq!(patched.decode().code(), Code::Nopd);
                let jump = patched.decode();
                assert_eq!(jump.code(), Code::Jmp_rel32_64);
                assert_eq!(jump.near_branch_target(), original.near_branch_target());
            }
        }
    }
}
