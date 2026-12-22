pub const UI_VS: &[u8] = include_bytes!("../dxil/ui_vs.dxil");
pub const UI_PS: &[u8] = include_bytes!("../dxil/ui_ps.dxil");
pub const GLASS_DOWN: &[u8] = include_bytes!("../dxil/glass_down.dxil");
pub const GLASS_UP: &[u8] = include_bytes!("../dxil/glass_up.dxil");
pub const RESOLVE: &[u8] = include_bytes!("../dxil/resolve.dxil");
pub const SHA256SUMS: &str = include_str!("../dxil/SHA256SUMS");

pub const UI_ROOT: &[u8] = include_bytes!("../dxil/ui_vs.rootsig");
pub const GLASS_DOWN_ROOT: &[u8] = include_bytes!("../dxil/glass_down.rootsig");
pub const GLASS_UP_ROOT: &[u8] = include_bytes!("../dxil/glass_up.rootsig");
pub const RESOLVE_ROOT: &[u8] = include_bytes!("../dxil/resolve.rootsig");

pub const ALL: [(&str, &[u8]); 9] = [
    ("ui_vs.dxil", UI_VS),
    ("ui_ps.dxil", UI_PS),
    ("glass_down.dxil", GLASS_DOWN),
    ("glass_up.dxil", GLASS_UP),
    ("resolve.dxil", RESOLVE),
    ("ui_vs.rootsig", UI_ROOT),
    ("glass_down.rootsig", GLASS_DOWN_ROOT),
    ("glass_up.rootsig", GLASS_UP_ROOT),
    ("resolve.rootsig", RESOLVE_ROOT),
];

fn read_u32(raw_bytes: &[u8], location: usize) -> Option<usize> {
    let byte = raw_bytes.get(location..location.checked_add(4)?)?;
    Some(u32::from_le_bytes(byte.try_into().ok()?) as usize)
}

pub fn part<'a>(container: &'a [u8], fourcc: &[u8; 4]) -> Option<&'a [u8]> {
    if container.get(..4)? != b"DXBC" {
        return None;
    }
    let total = read_u32(container, 28)?;
    (0..total).find_map(|index| {
        let u32 = read_u32(container, 32 + 4 * index)?;
        if container.get(u32..u32.checked_add(4)?)? != fourcc {
            return None;
        }
        let size = read_u32(container, u32 + 4)?;
        container.get(u32 + 8..(u32 + 8).checked_add(size)?)
    })
}

pub fn is_signed_dxil(container: &[u8]) -> bool {
    container.len() > 36
        && &container[..4] == b"DXBC"
        && container[4..20].iter().any(|&item| item != 0)
        && part(container, b"DXIL").is_some()
}

pub fn root_signature(container: &[u8]) -> Option<&[u8]> {
    part(container, b"RTS0")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn embedded_dxil_matches_the_recorded_hashes() {
        assert_eq!(SHA256SUMS.lines().count(), ALL.len());
        for (name, raw_bytes) in ALL {
            let text_line = SHA256SUMS
                .lines()
                .find(|this_line| this_line.split_whitespace().nth(1) == Some(name))
                .unwrap_or_else(|| panic!("{name} not in SHA256SUMS"));
            let expected = text_line.split_whitespace().next().unwrap();
            let contents: String = Sha256::digest(raw_bytes)
                .iter()
                .map(|item| format!("{item:02x}"))
                .collect();
            assert_eq!(contents, expected, "{name}");
        }
    }

    #[test]
    fn every_shader_is_signed_dxil() {
        for (name, raw_bytes) in &ALL[..5] {
            assert!(
                is_signed_dxil(raw_bytes),
                "{name} is not validator-signed DXIL"
            );
        }
    }

    #[test]
    fn embedded_root_signatures_match_the_extracted_ones() {
        for (shader, extracted) in [
            (UI_VS, UI_ROOT),
            (GLASS_DOWN, GLASS_DOWN_ROOT),
            (GLASS_UP, GLASS_UP_ROOT),
            (RESOLVE, RESOLVE_ROOT),
        ] {
            let embedded = root_signature(shader).expect("embedded RTS0");
            let file = root_signature(extracted).unwrap_or(extracted);
            assert_eq!(embedded, file);
        }
        assert_eq!(root_signature(GLASS_DOWN), root_signature(GLASS_UP));
        assert!(root_signature(UI_PS).is_none());
    }

    #[test]
    fn part_lookup_rejects_truncated_containers() {
        assert!(part(&UI_VS[..40], b"DXIL").is_none());
        assert!(part(b"DXBC", b"DXIL").is_none());
        assert!(part(&[], b"DXIL").is_none());
    }
}
