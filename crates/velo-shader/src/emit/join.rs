//! A function of our own joined into a translated program: its DXIL, as dxc prints it
//! (`dxc -Fc`), replayed instruction by instruction into the module the translator is
//! building, with the function's parameters taken from the program's own values.
//!
//! This is how a title program gets code of ours in the middle of it without a replacement
//! shader: the program is translated on the player's PC from the player's copy, and only our
//! function (compiled from `shaders/hdr/join.hlsl`, no line of which is the title's) is shipped.
//!
//! The function is compiled as the body of a probe pixel shader (`shaders/hdr/join_probe.hlsl`)
//! whose inputs are the parameters: `loadInput` of input signature element n is parameter n,
//! `storeOutput` is the result, and its three resources are the texture, the sampler and the
//! constants the caller hands over. The text is `join/hdr_join.ll` (made by
//! `tools/build-hdr-join.ps1`); it is data, read here, and part of the cache key of the
//! programs it is joined into (`by_hash::rules_for`).
//!
//! What is read of LLVM's text: `call` of `dx.op.*`, `fadd fsub fmul fdiv`, `add and or xor`,
//! `fcmp`, `icmp`, `select`, `bitcast`, `fptosi fptoui sitofp uitofp zext`, `extractvalue`,
//! `phi`, `br`, `ret void`. Anything else is an error, and the program is then translated
//! without the join.

use crate::det::HashMap;

use super::bitcode::{Attr, Bin, Cast, Term, Ty, V, pred};
use super::shader::Shader;

/// The HDR tone mapping's function (`shaders/hdr/join.hlsl`, `velo_hdr_join`).
pub(super) const HDR: &str = include_str!("join/hdr_join.ll");

/// What the function is called with: the program's values.
pub(super) struct Args {
    /// Input signature element -> its components (f32, or i32 for an integer parameter).
    pub inputs: Vec<Vec<V>>,
    /// The texture (resource class 0), the sampler (class 3) and the constants (class 2).
    pub texture: V,
    pub sampler: V,
    pub constants: V,
}

#[derive(Debug, Clone, PartialEq)]
enum Operand {
    Value(u32),
    Int(i64),
    Float(u32),
    Undef,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Float,
    I32,
    I8,
    I1,
    Handle,
    Other,
}

#[derive(Debug, Clone)]
enum Line {
    Label(u32),
    /// result, dx.op name, typed arguments (the opcode first)
    Call(Option<u32>, String, Vec<(Kind, Operand)>),
    Bin(u32, String, Kind, Operand, Operand),
    Cmp(u32, bool, String, Kind, Operand, Operand),
    Select(u32, Operand, Kind, Operand, Operand),
    Cast(u32, String, Kind, Operand, Kind),
    Extract(u32, u32, u32),
    Phi(u32, Kind, Vec<(Operand, u32)>),
    Br(u32),
    CondBr(Operand, u32, u32),
    Ret,
}

fn kind(contents: &str) -> Kind {
    match contents {
        "float" => Kind::Float,
        "i32" => Kind::I32,
        "i8" => Kind::I8,
        "i1" => Kind::I1,
        "%dx.types.Handle" => Kind::Handle,
        _ => Kind::Other,
    }
}

fn operand(contents: &str) -> Result<Operand, String> {
    let trim_result = contents.trim();
    if let Some(n) = trim_result.strip_prefix('%') {
        return n
            .parse()
            .map(Operand::Value)
            .map_err(|_| format!("not a value: {trim_result:?}"));
    }
    match trim_result {
        "undef" => return Ok(Operand::Undef),
        "true" => return Ok(Operand::Int(1)),
        "false" => return Ok(Operand::Int(0)),
        _ => {}
    }
    // (LLVM writes a float that has no short decimal form as the bits of the double)
    if let Some(h) = trim_result.strip_prefix("0x") {
        let bit_pattern =
            u64::from_str_radix(h, 16).map_err(|_| format!("not a number: {trim_result:?}"))?;
        return Ok(Operand::Float(
            (f64::from_bits(bit_pattern) as f32).to_bits(),
        ));
    }
    if trim_result.contains('e') || trim_result.contains('.') {
        return trim_result
            .parse::<f64>()
            .map(|item| Operand::Float((item as f32).to_bits()))
            .map_err(|_| format!("not a number: {trim_result:?}"));
    }
    trim_result
        .parse::<i64>()
        .map(Operand::Int)
        .map_err(|_| format!("not a number: {trim_result:?}"))
}

/// `type value` (a type may be `%dx.types.X`).
fn typed(contents: &str) -> Result<(Kind, Operand), String> {
    let (t, v) = contents
        .trim()
        .rsplit_once(' ')
        .ok_or_else(|| format!("not a typed value: {contents:?}"))?;
    Ok((kind(t.trim()), operand(v)?))
}

fn label(contents: &str) -> Result<u32, String> {
    contents
        .trim()
        .strip_prefix("label %")
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| format!("not a label: {contents:?}"))
}

fn parse_line(contents: &str) -> Result<Option<Line>, String> {
    // (dxc's note after an instruction: `  ; Name(parameters)`)
    let t = if contents.trim_start().starts_with(';') {
        contents.trim()
    } else {
        contents.split("  ; ").next().unwrap_or("").trim()
    };
    // (metadata after an instruction, such as a branch's hint, says nothing the join keeps)
    let trim_result = t.split(", !").next().unwrap_or("").trim();
    if trim_result.is_empty() || trim_result == "}" || trim_result.starts_with("define ") {
        return Ok(None);
    }
    if let Some(n) = trim_result.strip_prefix("; <label>:") {
        return n
            .trim()
            .parse()
            .map(|item| Some(Line::Label(item)))
            .map_err(|_| format!("not a label: {trim_result:?}"));
    }
    if trim_result.starts_with(';') {
        return Ok(None);
    }
    if trim_result == "ret void" {
        return Ok(Some(Line::Ret));
    }
    if let Some(remainder) = trim_result.strip_prefix("br ") {
        return Ok(Some(match remainder.strip_prefix("i1 ") {
            Some(c) => {
                let pieces: Vec<&str> = c.split(", ").collect();
                let [c, left, right] = pieces[..] else {
                    return Err(format!("not a branch: {trim_result:?}"));
                };
                Line::CondBr(operand(c)?, label(left)?, label(right)?)
            }
            None => Line::Br(label(remainder)?),
        }));
    }
    let (result, rhs) = match trim_result.split_once(" = ") {
        Some((r, rhs)) => (
            Some(
                r.trim()
                    .strip_prefix('%')
                    .and_then(|this_value| this_value.parse::<u32>().ok())
                    .ok_or_else(|| format!("not a result: {trim_result:?}"))?,
            ),
            rhs,
        ),
        None => (None, trim_result),
    };
    let (op, remainder) = rhs
        .split_once(' ')
        .ok_or_else(|| format!("not an instruction: {trim_result:?}"))?;
    let need = || result.ok_or_else(|| format!("no result: {trim_result:?}"));
    Ok(Some(match op {
        "call" => {
            let location = remainder
                .find("@dx.op.")
                .ok_or_else(|| format!("a call of something other than dx.op: {trim_result:?}"))?;
            let (name, arguments) = remainder[location + 7..]
                .split_once('(')
                .ok_or_else(|| format!("not a call: {trim_result:?}"))?;
            let arguments = arguments
                .trim_end()
                .strip_suffix(')')
                .ok_or_else(|| format!("not a call: {trim_result:?}"))?;
            Line::Call(
                result,
                name.to_string(),
                arguments.split(", ").map(typed).collect::<Result<_, _>>()?,
            )
        }
        "fadd" | "fsub" | "fmul" | "fdiv" | "add" | "sub" | "mul" | "and" | "or" | "xor"
        | "shl" | "lshr" => {
            let remainder = ["fast ", "nsw ", "nuw "]
                .iter()
                .fold(remainder, |r, f| r.strip_prefix(f).unwrap_or(r));
            let (type_id, operations) = remainder
                .split_once(' ')
                .ok_or_else(|| format!("not an operation: {trim_result:?}"))?;
            let (left, right) = operations
                .split_once(", ")
                .ok_or_else(|| format!("not an operation: {trim_result:?}"))?;
            Line::Bin(
                need()?,
                op.to_string(),
                kind(type_id),
                operand(left)?,
                operand(right)?,
            )
        }
        "fcmp" | "icmp" => {
            let remainder = remainder.strip_prefix("fast ").unwrap_or(remainder);
            let mut pieces = remainder.splitn(3, ' ');
            let (p, type_id, operations) = (
                pieces.next().unwrap_or(""),
                pieces.next().unwrap_or(""),
                pieces.next().unwrap_or(""),
            );
            let (left, right) = operations
                .split_once(", ")
                .ok_or_else(|| format!("not a compare: {trim_result:?}"))?;
            Line::Cmp(
                need()?,
                op == "fcmp",
                p.to_string(),
                kind(type_id),
                operand(left)?,
                operand(right)?,
            )
        }
        "select" => {
            let pieces: Vec<&str> = remainder.split(", ").collect();
            let [c, left, right] = pieces[..] else {
                return Err(format!("not a select: {trim_result:?}"));
            };
            let (type_id, first) = typed(left)?;
            Line::Select(need()?, typed(c)?.1, type_id, first, typed(right)?.1)
        }
        "bitcast" | "fptosi" | "fptoui" | "sitofp" | "uitofp" | "zext" => {
            let (origin, destination) = remainder
                .split_once(" to ")
                .ok_or_else(|| format!("not a cast: {trim_result:?}"))?;
            let (type_id, v) = typed(origin)?;
            Line::Cast(
                need()?,
                op.to_string(),
                type_id,
                v,
                kind(destination.trim()),
            )
        }
        "extractvalue" => {
            let (agg, index) = remainder
                .rsplit_once(", ")
                .ok_or_else(|| format!("not an extract: {trim_result:?}"))?;
            let Operand::Value(value) = typed(agg)?.1 else {
                return Err(format!("not an extract: {trim_result:?}"));
            };
            Line::Extract(
                need()?,
                value,
                index
                    .trim()
                    .parse()
                    .map_err(|_| format!("not an index: {trim_result:?}"))?,
            )
        }
        "phi" => {
            let (type_id, arms) = remainder
                .split_once(' ')
                .ok_or_else(|| format!("not a phi: {trim_result:?}"))?;
            let mut incoming = Vec::new();
            for arm in arms.split("], ") {
                let arm = arm
                    .trim()
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .trim();
                let (v, origin) = arm
                    .rsplit_once(", %")
                    .ok_or_else(|| format!("not a phi arm: {arm:?}"))?;
                incoming.push((
                    operand(v)?,
                    origin
                        .trim()
                        .parse()
                        .map_err(|_| format!("not a block: {arm:?}"))?,
                ));
            }
            Line::Phi(need()?, kind(type_id), incoming)
        }
        another => {
            return Err(format!(
                "an instruction the join does not read: {another} in {trim_result:?}"
            ));
        }
    }))
}

/// The function's blocks, by label, in the text's order: each its lines.
fn parse(contents: &str) -> Result<Vec<(u32, Vec<Line>)>, String> {
    let mut blocks: Vec<(u32, Vec<Line>)> = vec![(0, Vec::new())];
    for this_line in contents.lines() {
        match parse_line(this_line)? {
            Some(Line::Label(label)) => blocks.push((label, Vec::new())),
            Some(text_line) => blocks.last_mut().expect("the entry").1.push(text_line),
            None => {}
        }
    }
    Ok(blocks)
}

/// Resolve the compiler's class-local range IDs through its resource table.
type Resource = (u8, u32, u32);

fn resources(contents: &str) -> Result<HashMap<(u8, u32), Resource>, String> {
    let mut spans = HashMap::default();
    for text_line in contents
        .lines()
        .take_while(|text_line| !text_line.starts_with("define "))
    {
        let columns: Vec<_> = text_line.split_whitespace().collect();
        let [";", _, class, _, _, identifier, binding, total] = columns[..] else {
            continue;
        };
        let (class, prefix, id_prefix) = match class {
            "texture" => (0, "t", "T"),
            "UAV" => (1, "u", "U"),
            "cbuffer" => (2, "cb", "CB"),
            "sampler" => (3, "s", "S"),
            _ => continue,
        };
        let number = |text: &str| {
            text.parse::<u32>()
                .map_err(|_| format!("invalid resource declaration: {text_line}"))
        };
        let span = number(identifier.strip_prefix(id_prefix).unwrap_or(""))?;
        let (register, space) = binding.split_once(",space").unwrap_or((binding, "0"));
        let register = number(register.strip_prefix(prefix).unwrap_or(""))?;
        let space = number(space)?;
        if total != "1"
            || spans
                .insert((class, span), (class, space, register))
                .is_some()
        {
            return Err(format!("unsupported resource declaration: {text_line}"));
        }
    }
    Ok(spans)
}

fn kind_type(shader: &mut Shader, category: Kind) -> Result<Ty, String> {
    Ok(match category {
        Kind::Float => shader.t.f32,
        Kind::I32 => shader.t.i32,
        Kind::I8 => shader.m.int(8),
        Kind::I1 => shader.t.i1,
        Kind::Handle => shader.t.handle,
        Kind::Other => return Err("unsupported join value type".into()),
    })
}

/// The blocks in an order in which each comes after the blocks that dominate it: reverse
/// post-order from the entry.
fn order(blocks: &[(u32, Vec<Line>)]) -> Result<Vec<usize>, String> {
    let hash_map: HashMap<u32, usize> = blocks
        .iter()
        .enumerate()
        .map(|(index, block)| (block.0, index))
        .collect();
    let target = |label| {
        hash_map
            .get(label)
            .copied()
            .ok_or_else(|| format!("unknown branch target {label}"))
    };
    if hash_map.len() != blocks.len() {
        return Err("duplicate join block label".into());
    }
    let following = |number: usize| -> Result<Vec<usize>, String> {
        Ok(match blocks[number].1.last() {
            Some(Line::Br(first)) => vec![target(first)?],
            Some(Line::CondBr(_, left, right)) => vec![target(left)?, target(right)?],
            Some(Line::Ret) => Vec::new(),
            _ => return Err("join block has no terminator".into()),
        })
    };
    let mut visited = vec![false; blocks.len()];
    let mut post = Vec::with_capacity(blocks.len());
    let mut stack = vec![(0usize, 0usize)];
    visited[0] = true;
    while let Some((k, i)) = stack.pop() {
        let following_result = following(k)?;
        if i < following_result.len() {
            stack.push((k, i + 1));
            if !visited[following_result[i]] {
                visited[following_result[i]] = true;
                stack.push((following_result[i], 0));
            }
        } else {
            post.push(k);
        }
    }
    post.reverse();
    Ok(post)
}

/// Emits the function of `text` from `block` on, called with `args`. Gives the block the
/// program goes on in and the result's components (as `storeOutput` wrote them, by column).
pub(super) fn emit(
    shader: &mut Shader,
    block: usize,
    contents: &str,
    arguments: &Args,
) -> Result<(usize, Vec<V>), String> {
    let blocks = parse(contents)?;
    let spans = resources(contents)?;
    let ordered = order(&blocks)?;
    let label_at: HashMap<u32, usize> = blocks
        .iter()
        .enumerate()
        .map(|(this_index, this_block)| (this_block.0, this_index))
        .collect();
    if ordered.len() != blocks.len()
        || blocks
            .iter()
            .filter(|(_, lines)| matches!(lines.last(), Some(Line::Ret)))
            .count()
            != 1
    {
        return Err("join requires fully reachable blocks and one return".into());
    }
    // Leave the caller open until we have a complete, connected function.
    let host: Vec<_> = blocks.iter().map(|_| shader.m.new_block()).collect();
    let exit = shader.m.new_block();
    let mut values: HashMap<u32, V> = HashMap::default();
    // (constants read from the i32 form of the constant view: its results are i32)
    let mut cbuf: Vec<u32> = Vec::new();
    let mut phis: Vec<(V, Kind, Vec<(Operand, u32)>)> = Vec::new();
    let mut output: Vec<Option<V>> = Vec::new();
    fn value(
        shader: &mut Shader,
        values: &HashMap<u32, V>,
        this_kind: Kind,
        operand: &Operand,
    ) -> Result<V, String> {
        Ok(match (operand, this_kind) {
            (Operand::Value(n), _) => *values
                .get(n)
                .ok_or_else(|| format!("%{n} used before it is made"))?,
            (Operand::Float(bit_pattern), _) => shader.m.f32(*bit_pattern),
            (Operand::Int(v), Kind::Float) => shader.m.f32((*v as f32).to_bits()),
            (Operand::Int(v), Kind::I1) => shader.m.bool(*v != 0),
            (Operand::Int(v), Kind::I8) => shader.m.i8(*v as u8),
            (Operand::Int(v), _) => shader.m.i32(*v as u32),
            (Operand::Undef, category) => {
                let kind_type_result = kind_type(shader, category)?;
                shader.m.undef(kind_type_result)
            }
        })
    }
    for item in ordered {
        let second = host[item];
        for text_line in &blocks[item].1 {
            match text_line {
                Line::Label(_) => {}
                Line::Phi(r, kd, incoming) => {
                    let kind_type_result = kind_type(shader, *kd)?;
                    let phi = shader.m.phi(second, kind_type_result);
                    values.insert(*r, phi);
                    phis.push((phi, *kd, incoming.clone()));
                }
                Line::Bin(r, op, kd, x, y) => {
                    let code = match op.as_str() {
                        "fadd" | "add" => Bin::Add,
                        "fsub" | "sub" => Bin::Sub,
                        "fmul" | "mul" => Bin::Mul,
                        // (LLVM's one code for a signed or a float division)
                        "fdiv" => Bin::SDiv,
                        "and" => Bin::And,
                        "or" => Bin::Or,
                        "xor" => Bin::Xor,
                        "shl" => Bin::Shl,
                        "lshr" => Bin::LShr,
                        another => {
                            return Err(format!("an operation the join does not make: {another}"));
                        }
                    };
                    let (x, y) = (
                        value(shader, &values, *kd, x)?,
                        value(shader, &values, *kd, y)?,
                    );
                    values.insert(*r, shader.m.bin(second, code, x, y));
                }
                Line::Cmp(r, float, p, kd, x, y) => {
                    let code = match (float, p.as_str()) {
                        (true, "oeq") => pred::OEQ,
                        (true, "ogt") => pred::OGT,
                        (true, "oge") => pred::OGE,
                        (true, "olt") => pred::OLT,
                        (true, "ole") => pred::OLE,
                        (true, "ugt") => pred::UGT,
                        (true, "uge") => pred::UGE,
                        (true, "ult") => pred::ULT,
                        (true, "ule") => pred::ULE,
                        (true, "une") => pred::UNE,
                        (true, "ueq") => pred::UEQ,
                        (true, "ord") => pred::ORD,
                        (true, "uno") => pred::UNO,
                        (false, "eq") => 32,
                        (false, "ne") => 33,
                        (false, "ugt") => 34,
                        (false, "uge") => 35,
                        (false, "ult") => 36,
                        (false, "ule") => 37,
                        (false, "sgt") => 38,
                        (false, "sge") => 39,
                        (false, "slt") => 40,
                        (false, "sle") => 41,
                        _ => return Err(format!("a compare the join does not make: {p}")),
                    };
                    let (x, y) = (
                        value(shader, &values, *kd, x)?,
                        value(shader, &values, *kd, y)?,
                    );
                    values.insert(*r, shader.m.cmp(second, code, x, y));
                }
                Line::Select(r, c, kd, x, y) => {
                    let value_result = value(shader, &values, Kind::I1, c)?;
                    let (x, y) = (
                        value(shader, &values, *kd, x)?,
                        value(shader, &values, *kd, y)?,
                    );
                    values.insert(*r, shader.m.select(second, value_result, x, y));
                }
                Line::Cast(r, op, origin, v, destination) => {
                    let code = match op.as_str() {
                        "bitcast" => Cast::Bitcast,
                        "fptosi" => Cast::FpToSi,
                        "fptoui" => Cast::FpToUi,
                        "sitofp" => Cast::SiToFp,
                        "uitofp" => Cast::UiToFp,
                        "zext" => Cast::ZExt,
                        another => return Err(format!("a cast the join does not make: {another}")),
                    };
                    let value_result = value(shader, &values, *origin, v)?;
                    let kind_type_result = kind_type(shader, *destination)?;
                    values.insert(
                        *r,
                        shader.m.cast(second, code, value_result, kind_type_result),
                    );
                }
                Line::Extract(r, agg, index) => {
                    let a = *values
                        .get(agg)
                        .ok_or_else(|| format!("%{agg} used before it is made"))?;
                    let extract_result = shader.m.extract(second, a, *index);
                    let e = if cbuf.contains(agg) {
                        let this_f32 = shader.t.f32;
                        shader
                            .m
                            .cast(second, Cast::Bitcast, extract_result, this_f32)
                    } else {
                        extract_result
                    };
                    values.insert(*r, e);
                }
                Line::Call(r, name, a) => {
                    let Some((_, Operand::Int(opcode))) = a.first() else {
                        return Err(format!("dx.op.{name} without its opcode"));
                    };
                    let int = |o: Option<&(Kind, Operand)>| match o {
                        Some((_, Operand::Int(v))) => Ok(*v),
                        _ => Err(format!("dx.op.{name}: a number expected")),
                    };
                    match (name.as_str(), *opcode) {
                        ("createHandle", 57) => {
                            let class = int(a.get(1))? as u8;
                            let span = int(a.get(2))? as u32;
                            let index = int(a.get(3))? as u32;
                            let resource = spans
                                .get(&(class, span))
                                .copied()
                                .ok_or("unknown join resource range")?;
                            let h = match (resource, index, int(a.get(4))?) {
                                ((0, 0, 0), 0, 0) => arguments.texture,
                                ((3, 0, 0), 0, 0) => arguments.sampler,
                                ((2, 50, 13), 13, 0) => arguments.constants,
                                _ => {
                                    return Err(format!(
                                        "unsupported join resource {resource:?}, index {index}"
                                    ));
                                }
                            };
                            values.insert(r.ok_or("createHandle without a result")?, h);
                        }
                        ("loadInput.f32" | "loadInput.i32", 4) => {
                            let (element, column) =
                                (int(a.get(1))? as usize, int(a.get(3))? as usize);
                            let ok_or_else_result = arguments.inputs.get(element).and_then(|input| input.get(column)).ok_or_else(|| format!("the join reads parameter {element}.{column}, which it is not given"))?;
                            values
                                .insert(r.ok_or("loadInput without a result")?, *ok_or_else_result);
                        }
                        ("storeOutput.f32", 5) => {
                            let column = int(a.get(3))? as usize;
                            let value_result = value(
                                shader,
                                &values,
                                Kind::Float,
                                &a.get(4).ok_or("storeOutput without a value")?.1,
                            )?;
                            if output.len() <= column {
                                output.resize(column + 1, None);
                            }
                            output[column] = Some(value_result);
                        }
                        ("cbufferLoadLegacy.f32", 59) => {
                            let value_result = value(
                                shader,
                                &values,
                                Kind::Handle,
                                &a.get(1).ok_or("cbufferLoadLegacy without a handle")?.1,
                            )?;
                            let table_row = shader.m.i32(int(a.get(2))? as u32);
                            let cbuf_result = shader.t.cbuf_ret;
                            let operation_result = shader.op(
                                second,
                                "cbufferLoadLegacy.i32",
                                Attr::ReadOnly,
                                cbuf_result,
                                59,
                                &[value_result, table_row],
                            );
                            let ok_or_result = r.ok_or("cbufferLoadLegacy without a result")?;
                            cbuf.push(ok_or_result);
                            values.insert(ok_or_result, operation_result);
                        }
                        _ => {
                            let (ret, attribute) = match name.as_str() {
                                "unary.f32" | "binary.f32" | "tertiary.f32" | "dot2.f32"
                                | "dot3.f32" | "dot4.f32" => (shader.t.f32, Attr::ReadNone),
                                "isSpecialFloat.f32" => (shader.t.i1, Attr::ReadNone),
                                "sampleLevel.f32" => (shader.t.res_ret, Attr::ReadOnly),
                                another => return Err(format!("dx.op.{another} in the join")),
                            };
                            let mut vs = Vec::with_capacity(a.len() - 1);
                            for (kd, o) in &a[1..] {
                                vs.push(value(shader, &values, *kd, o)?);
                            }
                            let operation_result =
                                shader.op(second, name, attribute, ret, *opcode as u32, &vs);
                            values.insert(
                                r.ok_or_else(|| format!("dx.op.{name} without a result"))?,
                                operation_result,
                            );
                        }
                    }
                }
                Line::Br(a) => shader.m.terminate(second, Term::Br(host[label_at[a]])),
                Line::CondBr(c, x, y) => {
                    let value_result = value(shader, &values, Kind::I1, c)?;
                    shader.m.terminate(
                        second,
                        Term::CondBr(value_result, host[label_at[x]], host[label_at[y]]),
                    );
                }
                Line::Ret => shader.m.terminate(second, Term::Br(exit)),
            }
        }
    }
    for (phi, kd, incoming) in phis {
        let mut arms = Vec::with_capacity(incoming.len());
        for (o, origin) in &incoming {
            arms.push((
                value(shader, &values, kd, o)?,
                host[*label_at
                    .get(origin)
                    .ok_or_else(|| format!("a phi from block {origin}, which is not one"))?],
            ));
        }
        shader.m.set_phi(phi, arms);
    }
    let output: Vec<V> = output
        .into_iter()
        .collect::<Option<_>>()
        .ok_or("the join leaves a column of its result unwritten")?;
    if output.len() != 4 {
        return Err("the join requires four output columns".into());
    }
    shader.m.terminate(block, Term::Br(host[0]));
    Ok((exit, output))
}

pub(super) fn or_lut(joined: Result<Vec<V>, String>, lut: &[V], digest: u64) -> Vec<V> {
    joined.unwrap_or_else(|reason| {
        eprintln!("HDR-JOIN {digest:016x}: not joined: {reason}");
        lut.to_vec()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The HDR function's text is read whole: every line is one the join makes.
    #[test]
    fn the_hdr_function_is_read() {
        let blocks = parse(HDR).unwrap();
        assert!(blocks.len() > 100, "{} blocks", blocks.len());
        assert_eq!(
            order(&blocks).unwrap().len(),
            blocks.len(),
            "every block is reached from the entry"
        );
        let rets = blocks
            .iter()
            .flat_map(|block| &block.1)
            .filter(|l| matches!(l, Line::Ret))
            .count();
        assert_eq!(rets, 1);
    }

    #[test]
    fn an_unknown_binding_leaves_the_caller_open_and_keeps_the_lut() {
        let mut shader = Shader::new(true);
        let block = shader.m.new_block();
        let raw_handle = shader.m.undef(shader.t.handle);
        let arguments = Args {
            inputs: Vec::new(),
            texture: raw_handle,
            sampler: raw_handle,
            constants: raw_handle,
        };
        let content = "; extra texture f32 3d T0 t17,space2 1\n\
                    define void @main() {\n\
                    %1 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 0, i32 17, i1 false)\n\
                    ret void\n}";
        let result = emit(&mut shader, block, content, &arguments);
        assert!(result.as_ref().unwrap_err().contains("(0, 2, 17)"));
        assert!(shader.m.term(block).is_none());
        let lut = [shader.m.i32(1), shader.m.i32(2), shader.m.i32(3)];
        assert_eq!(or_lut(result.map(|(_, output)| output), &lut, 0), lut);
    }

    /// Replayed into a module: one exit, three result columns and the alpha the probe writes.
    #[test]
    fn the_hdr_function_is_emitted() {
        let mut shader = Shader::new(true);
        let block = shader.m.new_block();
        let callback = |shader: &mut Shader, x: f32| shader.m.f32(x.to_bits());
        let inputs = vec![
            vec![callback(&mut shader, 0.5), callback(&mut shader, 0.5)],
            vec![
                callback(&mut shader, 1.0),
                callback(&mut shader, 2.0),
                callback(&mut shader, 3.0),
            ],
            vec![
                callback(&mut shader, 1.0),
                callback(&mut shader, 2.0),
                callback(&mut shader, 3.0),
            ],
            vec![
                callback(&mut shader, 0.1),
                callback(&mut shader, 0.2),
                callback(&mut shader, 0.3),
            ],
            vec![callback(&mut shader, 1.0), callback(&mut shader, 0.0)],
            vec![shader.m.i32(1)],
        ];
        let raw_handle = shader.t.handle;
        let (texture, sampler, constants) = (
            shader.m.undef(raw_handle),
            shader.m.undef(raw_handle),
            shader.m.undef(raw_handle),
        );
        let (exit, output) = emit(
            &mut shader,
            block,
            HDR,
            &Args {
                inputs,
                texture,
                sampler,
                constants,
            },
        )
        .unwrap();
        assert_ne!(exit, block);
        assert_eq!(output.len(), 4);
        assert!(
            shader.m.term(block).is_some(),
            "the caller's block ends in the function's first branch"
        );
        assert!(
            shader.m.term(exit).is_none(),
            "the caller goes on in the exit block"
        );
    }
}
