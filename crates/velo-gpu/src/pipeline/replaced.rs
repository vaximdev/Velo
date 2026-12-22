//! Exact DXIL fingerprints of replacements with separately audited store kinds.

use velo_shader::emit::ROOT_CBV_SPACE;
use velo_shader::emit::SLOT_MEMORY;
use velo_shader::{Container, FourCC};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stores {
    Buffer,
    Image,
    Mixed,
}

const VERIFIED_BUFFERS: &[&str] = &[
    "07832293fcb31c47d1cb4b107ed3748ede73bbe9120102c1f5d4c8085df98985",
    "159a4abcbdaa9464212b83c5aa8ec22ed7af36dbbb26396bbd767c047e7666b9",
    "2973b8becf578b8c14c16e4d81fa7640ef45467fedb407bc3b358179af7c471b",
    "4d40de285866ef59b1cab515c89471398e5cabe7d055114fe75a9be4f0a84e42",
    "862ee1753f13a62d1276f9231a15558654f35ce80f95b42bb198fc4849f1079d",
    "891e7b8e8b2adb39bd1e20fe5dc8f5ec63c78162f41e220c0ec4b96bfe6d0768",
    "b2909bc5102ccd0d58c726e2d36150172186d7a0dbe0640e1c43ded5a450dc6d",
    "bc50da06e56649740e848a5c8a8dd92af64d40bbbbfefe090209a4c7e6578468",
    "c2ef7cbbc4c69c4b4a0bd0680942e8c7bba8f603ff3e0e2196cd58ab83d7019e",
    "c5ab4671e2825f2428c76855ee6a6ca6a1a1efb7354c014240c5e7a99a3a80b6",
    "cd4d74dc2632bc898491e30f4b055244ce1c4f9e34cfa4ce3c8b4494ce7bccef",
    "f08927154cd8ff0b786f1a4c861a9812678982a193d88d0c72748becec669af5",
    "f436ef21a1df2f39e369ac72085a05e6997e26cc027661f1b96305a655d80a89",
    "fc2956dbe27a671683f3e82f0a42d72674f0086af3dce37a4a28321c650437a2",
];

const VERIFIED_IMAGES: &[&str] = &[
    "012faa624dceb4d85b9049df0fb4d1106116833a5dbf430fba515d9a8b0d9ad1",
    "051c4936bd9604faa6e524c2a06068c7d1646101cf82461e0ba3c3dcad0b115a",
    "14cf2034f609983c0f9b918f44daa1a4e9c04ee799d98ea8dfb06d030c3199ca",
    "23bc3846a596ae75e8ab439dc533426b83113355586f92a8e68ca0bfb1044f53",
    "2aa7d9cc06073303999be8b4930141a1dc767f41d92ddc1b5e2fbe49e41dda0c",
    "4d1620a3a51a0ee5aa9a671897acef9125c37502e00474353585c205a73d785b",
    "5378858300bbc9c75973561fe0b7c4fb9b37c279233b01fd1eeedeb75c29c560",
    "57126d3b106dde5ccb277c8717a3b9cc897a946ce6a530381f6ac0ca65c27ced",
    "620537ea9bf8bc4d16adbc32e84b45c41fb0621c87d7c13681b8f0ab2b806168",
    "64a8c2fe16f5522104159cfa4f7b1048b6bfd2cb2bafa7989f339a2298b0186d",
    "66b9ed4cfb72f8a46d17acd5cbbe2d846947c0e37d65f96dd5bc05afc30d51e6",
    "9872885d6a144a04a71ca357852bff49d2b549142b1d2514f38ecd7f00a5eeb3",
    "9c39f32f4c4916a389a1e115ce16e4330f0283dbe3085dd989e2bd853a56ea5b",
    "af07feeb961e1be96e23298d7a8af9be5d938999f5c50251fcb2d7e2b72b3ac5",
    "af701e1218837ea3dce5d45a6ce5cbaa2f5141a9cb547b0cf317867bda624f0f",
    "bfa01d3ee22b6eac52f5eb57149482fcac63366f458da3f55ec8cb70dff18c7a",
    "c06413356eb83f908e880f5e96524d98c7726301b3253189afe8c269aa475bd6",
    "ca4ccc9d476704ba82af9b8593d4d1d5d8eaf05a9bec61bfc37dd6167400a020",
    "cd508f40a85374e1e034b4ddbd2fcc457484f093a8a2c34f41a51420db4663c6",
    "d2ef49c44f821ccd11d1319511570744001b39e02e7ed98195a30aeaf8b3a220",
    "d48db7596ab85f01eb658904ceb8fac0824079785c495723cdb6110cc5dfbd94",
    "ee82bf3eaee94138095582f4c65de12967250268ac7c935ebeaca647752f4453",
    "f1599fa380bb50d80afeb5b4f1100585f7a83c9b892b4d3b3ac1100314d458e4",
    "f2e3bc7b08e81c9e33db90a21e7fe7b75979c851c489e653b6e2a871291bbccb",
    "f3e6287d25f10281dca56aab559adb35d4b014d54de0242e901ff58b60ce7515",
    "f72105da77053f88d9ee7902e301cc284e09f3c06b0d0308a7d8201f7cbe33bd",
];

const VERIFIED_BOTH: &[&str] = &[
    "63ffc760e8c0b64c4712bafca685cf54b5e68397616c7fdb1ee81c52dfabd889",
    "6da964bb72c183bd80a5de3b94f30440125c632409ce300c541957607afd54ca",
];

fn classify_hash(digest: &str) -> Option<Stores> {
    if VERIFIED_BUFFERS.binary_search(&digest).is_ok() {
        Some(Stores::Buffer)
    } else if VERIFIED_IMAGES.binary_search(&digest).is_ok() {
        Some(Stores::Image)
    } else if VERIFIED_BOTH.binary_search(&digest).is_ok() {
        Some(Stores::Mixed)
    } else {
        None
    }
}

pub(crate) fn classify(dxil: &[u8]) -> Option<Stores> {
    let container = Container::parse(dxil).ok()?;
    if !no_raw_memory(&container)? {
        return None;
    }
    let piece = container.part(FourCC::DXIL)?.data;
    classify_hash(blake3::hash(piece).to_hex().as_str())
}

fn no_raw_memory(container: &Container<'_>) -> Option<bool> {
    let psv = container.part(FourCC::PSV0)?.data;
    let data_word = |location: usize| {
        Some(u32::from_le_bytes(
            psv.get(location..location.checked_add(4)?)?
                .try_into()
                .ok()?,
        ))
    };
    let details = data_word(0)? as usize;
    let total = data_word(details.checked_add(4)?)? as usize;
    if total == 0 {
        return Some(true);
    }
    let stride = data_word(details.checked_add(8)?)? as usize;
    let begin = details.checked_add(12)?;
    let finish = begin.checked_add(total.checked_mul(stride)?)?;
    if stride < 16 || finish > psv.len() {
        return None;
    }
    let memory = u32::from(SLOT_MEMORY);
    for index in (begin..finish).step_by(stride) {
        if data_word(index + 4)? == ROOT_CBV_SPACE
            && data_word(index + 8)? <= memory
            && memory <= data_word(index + 12)?
        {
            return Some(false);
        }
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audited_fingerprints_have_exactly_one_store_kind() {
        for (list, expected, total) in [
            (VERIFIED_BUFFERS, Stores::Buffer, 14),
            (VERIFIED_IMAGES, Stores::Image, 26),
            (VERIFIED_BOTH, Stores::Mixed, 2),
        ] {
            assert_eq!(list.len(), total);
            assert!(list.windows(2).all(|pair| pair[0] < pair[1]));
            for digest in list {
                assert_eq!(classify_hash(digest), Some(expected));
            }
        }
        assert_eq!(classify_hash(&"0".repeat(64)), None);
        assert_eq!(classify(b"short container"), None);
    }
}
