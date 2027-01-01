use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{Op, Target};
use std::ops::ControlFlow;
use std::sync::OnceLock;

fn locate(image: &Image) -> Result<(usize, usize), String> {
    let actions = b"incoming-call-actions";
    let mut rows = crate::patches::locate::functions_referencing(image, actions).into_iter();
    let Some(row) = rows.next().filter(|_| rows.next().is_none()) else {
        return Err("incoming call actions missing or ambiguous".into());
    };
    let (_, end) = image.function_bounds(row).ok_or("incoming call bounds missing")?;
    let mut labels = Vec::new();
    let mut children = Vec::new();
    flow::walk::<()>(image, row, end, |ins, state| {
        let target = match ins.op {
            Op::Call(Target::Direct(target)) => Some(target),
            Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
            _ => None,
        };
        let Some(target) = target else {
            return ControlFlow::Continue(());
        };
        if let Value::Returned(Some(builder)) = state.argument(1) {
            children.push((builder, target));
        }
        if let Value::Address(name) = state.argument(1)
            && let Value::Constant(len) = state.argument(2)
            && len <= actions.len() as u64
            && let Value::Loaded {
                from: Holder::Argument(0),
                offset,
                size: 8,
            } = state.argument(3)
            && let Some(label @ (b"incoming-call-actions" | b"incoming-call-dismiss" | b"incoming-call-join")) =
                image.read(name, len as usize)
        {
            labels.push((label, ins.at, target, offset));
        }
        ControlFlow::Continue(())
    });
    let [
        (b"incoming-call-actions", site, bind, key),
        (b"incoming-call-dismiss", _, dismiss, first),
        (b"incoming-call-join", _, join, second),
    ] = labels[..]
    else {
        return Err(format!("expected three incoming call controls, found {}", labels.len()));
    };
    if bind != dismiss || bind != join || key != first || key != second {
        return Err("incoming call controls use different keys".into());
    }
    let appends: Vec<_> = children
        .into_iter()
        .filter_map(|(builder, target)| (builder == bind).then_some(target))
        .collect();
    let [a, b] = appends[..] else {
        return Err(format!("expected two call actions, found {}", appends.len()));
    };
    if a != b {
        return Err("incoming call actions use different containers".into());
    }
    crate::patches::leyline::verify_append(image, a)?;
    arguments::forwards(image, bind, 4).map_err(|error| error.describe("incoming call action key"))?;
    Ok((site, bind))
}

type Key = unsafe extern "C-unwind" fn(usize, *const u8, usize, u64) -> usize;
pub(crate) static ORIGINAL: OnceLock<Key> = OnceLock::new();

pub(crate) fn actions(key: u64) -> Vec<super::extensions::ExtensionEntry> {
    let [entries] = super::extensions::visible_matching(["incoming_call"], |entry| {
        entry.meta["node"].is_object()
            && ["channelId", "messageId"]
                .iter()
                .any(|field| entry.meta[*field].as_str().and_then(|id| id.parse().ok()) == Some(key))
    });
    entries
}

pub(crate) fn install(image: &Image) -> String {
    let result = locate(image).and_then(|(site, bind)| {
        let detour = super::message_decorations::append_call_actions as *const () as usize;
        crate::utils::hook::replace_direct_call(image, site, bind, detour, || {
            // SAFETY: locate verifies the four arguments and the returned box at the call site.
            let original = unsafe { std::mem::transmute::<usize, Key>(bind) };
            ORIGINAL
                .set(original)
                .map_err(|_| "incoming call actions already installed")
        })
    });
    match result {
        Ok(()) => "incoming_call: hooked call actions".into(),
        Err(error) => format!("incoming_call: {error}"),
    }
}

#[test]
fn locates_incoming_call_actions() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let (site, bind) = locate(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "incoming_call");
        pins.address("actions", site);
        pins.address("key", bind);
    }
}
