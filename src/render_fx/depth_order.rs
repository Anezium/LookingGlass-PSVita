//! Stable back-to-front order for large particle sets and the joint alpha list.
//! All four bytes of the transformed depth include the sign of zero and
//! the NaN payload, just as in descending f32::total_cmp.
// Only one attached set is sorted at a time. Share its second array on the
// renderer thread instead of adding a spare buffer to every emitter.
thread_local! {
    static ATTACHED: std::cell::RefCell<Vec<(usize, f32)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn attached(list: &mut [(usize, f32)]) {
    if list.len() < 384 {
        list.sort_by(|a, b| b.1.total_cmp(&a.1));
    } else {
        ATTACHED.with(|s| sort(list, &mut s.borrow_mut(), |p| p.1));
    }
}

#[inline]
fn key(depth: f32) -> u32 {
    let bits = depth.to_bits();
    if bits >> 31 == 0 { bits ^ 0x7fff_ffff } else { bits }
}

pub(crate) fn sort<T: Copy>(list: &mut [T], scratch: &mut Vec<T>, depth: impl Fn(&T) -> f32) {
    if list.len() < 192 {
        list.sort_by(|a, b| depth(b).total_cmp(&depth(a)));
        return;
    }
    let mut counts = [[0usize; 256]; 4];
    let mut ordered = true;
    let mut previous = 0;
    for value in list.iter() {
        let bits = key(depth(value));
        ordered &= previous <= bits;
        previous = bits;
        for (bins, byte) in counts.iter_mut().zip(bits.to_le_bytes()) {
            bins[byte as usize] += 1;
        }
    }
    if ordered { return; }
    scratch.resize(list.len(), list[0]);
    let mut in_scratch = false;
    for (shift, bins) in counts.iter_mut().enumerate() {
        let mut sum = 0;
        if bins.iter().any(|&count| count == list.len()) { continue; }
        for count in bins.iter_mut() {
            let n = *count;
            *count = sum;
            sum += n;
        }
        let (src, dst): (&[T], &mut [T]) = if in_scratch {
            (scratch.as_slice(), list)
        } else {
            (list, scratch.as_mut_slice())
        };
        // Forward scattering is stable. Equal depths keep their input order
        // through every pass, including ties between world, actors and FX.
        for value in src {
            let byte = (key(depth(value)) >> (shift * 8)) as u8;
            let index = &mut bins[byte as usize];
            dst[*index] = *value;
            *index += 1;
        }
        in_scratch = !in_scratch;
    }
    if in_scratch { list.copy_from_slice(scratch); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_across_ties_non_finite_values_and_uniform_bytes() {
        let mut scratch = Vec::new();
        let mut seed = 37u32;
        for n in [0, 1, 2, 191, 192, 193, 513, 8192, 270] {
            for mask in [0, 0xff, 0x00ff_ffff, u32::MAX] {
                let mut list: Vec<_> = (0..n).map(|i| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let depth = match i % 11 {
                        1 => 0., 2 => -0., 3 => f32::NAN, 4 => f32::NEG_INFINITY,
                        5 => f32::INFINITY, 6 => -f32::NAN, _ => f32::from_bits(seed),
                    };
                    (depth.to_bits() & mask, i)
                }).collect();
                let mut reference = list.clone();
                reference.sort_by(|a,b| f32::from_bits(b.0).total_cmp(&f32::from_bits(a.0)));
                sort(&mut list, &mut scratch, |v| f32::from_bits(v.0));
                assert_eq!(list, reference);
                sort(&mut list, &mut scratch, |v| f32::from_bits(v.0));
                assert_eq!(list, reference);
            }
        }
    }
}
