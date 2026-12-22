use crate::*;
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Receipt {
    pub v: u32,
    pub root_id: String,
    pub identity: Identity,
    pub namespace: String,
    pub device_policy: String,
    pub fresh: bool,
}
#[derive(Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Same,
    Partial,
    New,
    Unknown,
}
/// Inputs come from signed metadata and an engine receipt only. Independent
/// segment IDs are authoritative only inside a compatible outer namespace.
pub fn verdict(incoming: &Receipt, previous: Option<&Receipt>) -> Verdict {
    let Some(old) = previous else {
        return Verdict::Unknown;
    };
    if [incoming, old].iter().any(|item| {
        !item.fresh
            || item.v != 1
            || item.root_id.is_empty()
            || item.namespace.is_empty()
            || item.device_policy.is_empty()
            || item.identity.validate().is_err()
    }) {
        return Verdict::Unknown;
    }
    let (left, right) = (&incoming.identity, &old.identity);
    if incoming.root_id != old.root_id
        || incoming.namespace != old.namespace
        || incoming.device_policy != old.device_policy
        || left.abi != right.abi
    {
        return Verdict::New;
    }
    if left == right {
        return Verdict::Same;
    }
    let common = left
        .segments
        .iter()
        .filter(|(k, v)| right.segments.get(*k) == Some(*v))
        .count();
    if common > 0 && common < left.segments.len() {
        Verdict::Partial
    } else {
        Verdict::New
    }
}
#[test]
fn receipt_only() {
    let repeat_result = "a".repeat(64);
    let receipt = Receipt {
        v: 1,
        root_id: "r".into(),
        namespace: "n".into(),
        device_policy: "p".into(),
        fresh: true,
        identity: Identity {
            shader_hash: repeat_result.clone(),
            pack: repeat_result.clone(),
            tune: repeat_result.clone(),
            abi: "v1".into(),
            segments: Map::from([
                ("a".into(), repeat_result.clone()),
                ("b".into(), repeat_result),
            ]),
        },
    };
    let mut this_receipt = receipt.clone();
    assert_eq!(verdict(&receipt, None), Verdict::Unknown);
    assert_eq!(verdict(&receipt, Some(&this_receipt)), Verdict::Same);
    this_receipt.identity.segments.remove("a");
    assert_eq!(verdict(&receipt, Some(&this_receipt)), Verdict::Partial);
    this_receipt.namespace.push('x');
    assert_eq!(verdict(&receipt, Some(&this_receipt)), Verdict::New);
    this_receipt.fresh = false;
    assert_eq!(verdict(&receipt, Some(&this_receipt)), Verdict::Unknown)
}
