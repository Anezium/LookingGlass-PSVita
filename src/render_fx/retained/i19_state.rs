//! Diagnostic (I19): per-draw GL state work of the retained programs, to split the
//! fog-free twin's cost. Host builds with `sim_maps_probe` count every frame; Vita
//! builds count only while the spike log is on and print with the fog-free route on.
//! Nothing here changes what is drawn or which GL calls are made.
use super::count;
use crate::render::uniform_fields::Traffic;

thread_local! {
    /// Blend index each retained bank last drew with: vitaGL re-patches a program's
    /// fragment program when the current blend differs from the one it last drew with
    /// (`custom_shaders.c` `setup_frag_program`). Index 10 is the full program.
    static LAST_BLEND: std::cell::Cell<[u16; 11]> = const { std::cell::Cell::new([u16::MAX; 11]) };
}

/// Host builds count only with `LOOKING_GLASS_I19_STATE` set, so other host runs keep
/// their frame signatures.
pub(super) fn host_enabled() -> bool {
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LOOKING_GLASS_I19_STATE").is_some())
    }
    #[cfg(not(all(feature = "sim_maps_probe", not(target_os = "vita"))))]
    { false }
}

fn twin_pair(a: usize, b: usize) -> bool {
    let n = crate::render::BLEND_COUNT;
    let band = |k: usize| k / n;
    let (lo, hi) = if band(a) < band(b) { (a, b) } else { (b, a) };
    matches!((band(lo), band(hi)), (5, 9) | (6, 10)) && lo % n == hi % n
}

#[allow(clippy::too_many_arguments)]
pub(super) fn observe(previous: Option<(usize, bool, bool)>, current: (usize, bool, bool), bank: Option<usize>,
    blend: usize, apply: [bool; 3], cold: bool, traffic: Traffic, twin: bool, effect: bool) {
    let twin_switch = apply[0] && previous.is_some_and(|p| p.1 == current.1 && twin_pair(p.0, current.0));
    let bank_slot = bank.unwrap_or(10).min(10);
    let repatch = LAST_BLEND.with(|b| {
        let mut v = b.get();
        let changed = v[bank_slot] != blend as u16;
        v[bank_slot] = blend as u16;
        b.set(v);
        changed
    });
    #[cfg(target_os = "vita")]
    {
        let _ = (count, traffic, twin, effect);
        crate::spike_log::actor_state([u32::from(apply[0]), u32::from(twin_switch), u32::from(cold), u32::from(repatch)]);
    }
    #[cfg(not(target_os = "vita"))]
    {
        let side = if effect { 1 } else { 0 };
        let names: [[&'static str; 9]; 2] = [
            ["i19_actor_draws", "i19_actor_state_applies", "i19_actor_twin_switches", "i19_actor_binding_applies",
             "i19_actor_cold_field_applies", "i19_actor_uniform_calls", "i19_actor_uniform_bytes",
             "i19_actor_frag_repatch_model", "i19_actor_twin_draws"],
            ["i19_fx_draws", "i19_fx_state_applies", "i19_fx_twin_switches", "i19_fx_binding_applies",
             "i19_fx_cold_field_applies", "i19_fx_uniform_calls", "i19_fx_uniform_bytes",
             "i19_fx_frag_repatch_model", "i19_fx_twin_draws"],
        ];
        let values = [1, u64::from(apply[0]), u64::from(twin_switch), u64::from(apply[1]), u64::from(cold),
            traffic.calls, traffic.bytes, u64::from(repatch), u64::from(twin)];
        for (name, value) in names[side].into_iter().zip(values) {
            if value != 0 { count(name, value); }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn twin_pairs_are_lean_and_fog_free_banks_with_the_same_blend() {
        let n = crate::render::BLEND_COUNT;
        assert!(super::twin_pair(5 * n + 2, 9 * n + 2));
        assert!(super::twin_pair(10 * n + 1, 6 * n + 1));
        assert!(!super::twin_pair(5 * n + 2, 9 * n + 3));
        assert!(!super::twin_pair(5 * n, 6 * n));
        assert!(!super::twin_pair(2, 9 * n + 2));
    }
}
