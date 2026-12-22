//! Instruction text in AMD's SP3 assembly syntax.

use super::fields;
use std::fmt::{self, Display, Write};

use super::fields::{Cache, Dpp, Fields, NULL, Operand, Valu};
use super::{Encoding, Instruction};

impl Instruction {
    /// The instruction in SP3 syntax, e.g. `v_add_f32 v1, 0.5, v8`.
    /// Branch targets are written `label_<byte offset>`.
    pub fn text(&self, wave64: bool) -> String {
        let name = self.name().unwrap_or("?");
        let operations = operands(self, name, &self.fields(wave64));
        if operations.is_empty() {
            name.to_owned()
        } else {
            format!("{name} {operations}")
        }
    }
}

impl Display for Operand {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            Operand::Scalar { code, dwords: 1 } => formatter.write_str(&scalar_name(code)),
            Operand::Scalar {
                code: 106,
                dwords: 2,
            } => formatter.write_str("vcc"),
            Operand::Scalar {
                code: 126,
                dwords: 2,
            } => formatter.write_str("exec"),
            Operand::Scalar { code, dwords } if code < 106 => {
                write!(formatter, "s[{code}:{}]", code + dwords - 1)
            }
            Operand::Scalar { code, dwords } if (108..124).contains(&code) => {
                write!(
                    formatter,
                    "ttmp[{}:{}]",
                    code - 108,
                    code - 108 + dwords - 1
                )
            }
            Operand::Scalar { code, .. } => formatter.write_str(&scalar_name(code)),
            Operand::Vector {
                reg: register,
                dwords: 1,
            } => write!(formatter, "v{register}"),
            Operand::Vector {
                reg: register,
                dwords,
            } => {
                write!(
                    formatter,
                    "v[{register}:{}]",
                    register as u32 + dwords as u32 - 1
                )
            }
            Operand::Const(code) => formatter.write_str(&const_name(code)),
            Operand::Literal(value) => write!(formatter, "lit(0x{value:08x})"),
            Operand::Attr { index, chan, .. } => write!(
                formatter,
                "attr{index}.{}",
                ['x', 'y', 'z', 'w'][usize::from(chan & 3)]
            ),
        }
    }
}

fn scalar_name(code: u8) -> String {
    match code {
        0..=105 => format!("s{code}"),
        106 => "vcc_lo".into(),
        107 => "vcc_hi".into(),
        108..=123 => format!("ttmp{}", code - 108),
        124 => "m0".into(),
        125 => "null".into(),
        126 => "exec_lo".into(),
        _ => "exec_hi".into(),
    }
}

fn const_name(code: u8) -> String {
    match code {
        128..=192 => (i32::from(code) - 128).to_string(),
        193..=208 => (192 - i32::from(code)).to_string(),
        240 => "0.5".into(),
        241 => "-0.5".into(),
        242 => "1.0".into(),
        243 => "-1.0".into(),
        244 => "2.0".into(),
        245 => "-2.0".into(),
        246 => "4.0".into(),
        247 => "-4.0".into(),
        248 => "0.15915494".into(),
        235 => "src_shared_base".into(),
        236 => "src_shared_limit".into(),
        237 => "src_private_base".into(),
        238 => "src_private_limit".into(),
        239 => "src_pops_exiting_wave_id".into(),
        251 => "src_vccz".into(),
        252 => "src_execz".into(),
        253 => "src_scc".into(),
        254 => "src_lds_direct".into(),
        _ => format!("<src {code}>"),
    }
}

fn join(operations: impl IntoIterator<Item = String>) -> String {
    operations.into_iter().collect::<Vec<_>>().join(", ")
}

fn operands(instruction: &Instruction, name: &str, fields: &Fields) -> String {
    let mut output = String::new();
    match fields {
        Fields::Sop {
            dst,
            src: source,
            imm,
        } => {
            let registers = join(dst.iter().chain(source).map(|item| item.to_string()));
            output = match (name, imm) {
                ("s_getreg_b32", Some(imm)) => format!("{registers}, {}", hwreg(*imm)),
                ("s_setreg_b32" | "s_setreg_imm32_b32", Some(imm)) => {
                    format!("{}, {registers}", hwreg(*imm))
                }
                ("s_call_b64", Some(imm)) => format!("{registers}, {}", label(instruction, *imm)),
                (_, Some(imm)) if registers.is_empty() => format!("0x{imm:04x}"),
                (_, Some(imm)) => format!("{registers}, 0x{imm:04x}"),
                (_, None) => registers,
            };
        }
        Fields::Sopp { imm } => {
            output = match name {
                "s_endpgm"
                | "s_barrier"
                | "s_code_end"
                | "s_endpgm_saved"
                | "s_endpgm_ordered_ps_done"
                | "s_wakeup"
                | "s_icache_inv"
                | "s_ttracedata" => String::new(),
                "s_branch" => label(instruction, *imm),
                this_name if this_name.starts_with("s_cbranch_") => label(instruction, *imm),
                "s_waitcnt" => waitcnt(*imm),
                "s_sendmsg" | "s_sendmsghalt" => sendmsg(*imm),
                _ => format!("0x{imm:04x}"),
            };
        }
        Fields::Smem {
            data: payload,
            base,
            offset: displacement,
            soffset,
            cache,
        } => {
            if let Some(payload) = payload {
                let off = match (soffset, displacement) {
                    (Operand::Scalar { code: NULL, .. }, 0) => soffset.to_string(),
                    (Operand::Scalar { code: NULL, .. }, _) => {
                        format!("0x{:06x}", displacement & 0x1F_FFFF)
                    }
                    (_, 0) => soffset.to_string(),
                    _ => format!("{soffset} offset:0x{:06x}", displacement & 0x1F_FFFF),
                };
                output = format!("{payload}, {base}, {off}");
            }
            flags(&mut output, cache, false);
        }
        Fields::Valu(this_valu) => output = valu(name, this_valu, instruction.encoding),
        Fields::Vintrp {
            dst,
            src: source,
            attr: attribute,
        } => {
            let source = match (name, source) {
                ("v_interp_mov_f32", Operand::Const(p)) => ["p10", "p20", "p0"]
                    .get(usize::from(*p))
                    .map_or("p?".into(), |value| value.to_string()),
                _ => source.to_string(),
            };
            output = format!("{dst}, {source}, {attribute}");
        }
        Fields::Ds {
            dst,
            addr: address,
            data: payload,
            offset0,
            offset1,
            gds,
        } => {
            output = join(
                dst.iter()
                    .chain(address)
                    .chain(payload)
                    .map(|item| item.to_string()),
            );
            if fields::ds_pair(name) {
                if *offset0 != 0 {
                    let _ = write!(output, " offset0:{offset0}");
                }
                if *offset1 != 0 {
                    let _ = write!(output, " offset1:{offset1}");
                }
            } else {
                let displacement = u16::from(*offset1) << 8 | u16::from(*offset0);
                if displacement != 0 {
                    let _ = write!(output, " offset:{displacement}");
                }
            }
            if *gds {
                output.push_str(" gds");
            }
        }
        Fields::Buffer {
            data: payload,
            addr: address,
            rsrc,
            soffset,
            offset: displacement,
            offen,
            idxen,
            format,
            lds,
            tfe,
            cache,
        } => {
            if let Some(payload) = payload {
                output = format!("{payload}, {address}, {rsrc}, {soffset}");
                if *idxen {
                    output.push_str(" idxen");
                }
                if *offen {
                    output.push_str(" offen");
                }
                if *displacement != 0 {
                    let _ = write!(output, " offset:{displacement}");
                }
                if let Some(format) = format {
                    let _ = write!(output, " format:[{}]", buffer_format(*format));
                }
            }
            flags(&mut output, cache, false);
            if *lds {
                output.push_str(" lds");
            }
            if *tfe {
                output.push_str(" tfe");
            }
        }
        Fields::Image {
            data: payload,
            addr: address,
            rsrc,
            sampler,
            dmask,
            dim: dimension,
            unorm,
            r128,
            a16,
            d16,
            tfe,
            lwe,
            cache,
        } => {
            let address = match address.as_slice() {
                [single] => single.to_string(),
                many => format!(
                    "[{}]",
                    many.iter()
                        .map(|this_many| this_many.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            };
            output = join(
                [payload.to_string(), address, rsrc.to_string()]
                    .into_iter()
                    .chain(sampler.map(|this_sampler| this_sampler.to_string())),
            );
            if *dmask != 1 {
                let _ = write!(output, " dmask:0x{dmask:x}");
            }
            let dimensions = [
                "1D",
                "2D",
                "3D",
                "CUBE",
                "1D_ARRAY",
                "2D_ARRAY",
                "2D_MSAA",
                "2D_MSAA_ARRAY",
            ];
            let _ = write!(
                output,
                " dim:SQ_RSRC_IMG_{}",
                dimensions[usize::from(*dimension & 7)]
            );
            for (enabled, contents) in [(*r128, "r128"), (*unorm, "unorm")] {
                if enabled {
                    output.push(' ');
                    output.push_str(contents);
                }
            }
            flags(&mut output, cache, true);
            for (enabled, contents) in [(*a16, "a16"), (*d16, "d16"), (*tfe, "tfe"), (*lwe, "lwe")]
            {
                if enabled {
                    output.push(' ');
                    output.push_str(contents);
                }
            }
        }
        Fields::Flat {
            dst,
            addr: address,
            data: payload,
            saddr,
            offset: displacement,
            lds,
            cache,
        } => {
            let address = address.map_or("off".into(), |this_address| this_address.to_string());
            output = join(
                dst.iter()
                    .map(|this_target| this_target.to_string())
                    .chain([address])
                    .chain(payload.iter().chain(saddr).map(|item| item.to_string())),
            );
            if *displacement != 0 {
                let _ = write!(output, " inst_offset:{displacement}");
            }
            flags(&mut output, cache, false);
            if *lds {
                output.push_str(" lds");
            }
        }
        Fields::Exp {
            target,
            src: source,
            compr,
            done: finished,
            vm,
        } => {
            let target = match *target {
                0..=7 => format!("mrt{target}"),
                8 => "mrtz".into(),
                9 => "null".into(),
                12..=15 => format!("pos{}", target - 12),
                20 => "prim".into(),
                32..=63 => format!("param{}", target - 32),
                _ => format!("<target {target}>"),
            };
            output =
                join([target].into_iter().chain(source.iter().map(|this_source| {
                    this_source.map_or("off".into(), |value| value.to_string())
                })));
            for (enabled, contents) in [(*finished, " done"), (*compr, " compr"), (*vm, " vm")] {
                if enabled {
                    output.push_str(contents);
                }
            }
        }
    }
    output
}

/// Cache flags; images write `dlc` first.
fn flags(output: &mut String, cache: &Cache, dlc_first: bool) {
    let dlc = (cache.dlc, " dlc");
    let (first, latest) = if dlc_first {
        (dlc, (false, ""))
    } else {
        ((false, ""), dlc)
    };
    for (enabled, contents) in [first, (cache.glc, " glc"), (cache.slc, " slc"), latest] {
        if enabled {
            output.push_str(contents);
        }
    }
    if output.starts_with(' ') {
        output.remove(0);
    }
}

fn label(instruction: &Instruction, imm: u16) -> String {
    let target =
        instruction.offset as i64 + 4 * instruction.words.len() as i64 + 4 * i64::from(imm as i16);
    format!("label_{target:04X}")
}

fn hwreg(imm: u16) -> String {
    let (identifier, displacement, size) = (imm & 0x3F, imm >> 6 & 0x1F, (imm >> 11 & 0x1F) + 1);
    let name = match identifier {
        1 => "HW_REG_MODE".into(),
        20 => "HW_REG_SHADER_FLAT_SCRATCH_LO".into(),
        21 => "HW_REG_SHADER_FLAT_SCRATCH_HI".into(),
        25 => "HW_REG_POPS_PACKER".into(),
        _ => identifier.to_string(),
    };
    if displacement == 0 && size == 32 {
        format!("hwreg({name})")
    } else {
        format!("hwreg({name}, {displacement}, {size})")
    }
}

fn waitcnt(imm: u16) -> String {
    let vm = imm & 0xF | (imm >> 14) << 4;
    let exp = imm >> 4 & 7;
    let lgkm = imm >> 8 & 0x3F;
    let mut parts = Vec::new();
    if vm != 0x3F {
        parts.push(format!("vmcnt({vm})"));
    }
    if exp != 7 {
        parts.push(format!("expcnt({exp})"));
    }
    if lgkm != 0x3F {
        parts.push(format!("lgkmcnt({lgkm})"));
    }
    if matches!(parts.len(), 0 | 3) {
        return format!("0x{imm:04x}");
    }
    parts.join(" & ")
}

fn sendmsg(imm: u16) -> String {
    let (notice, operation, stream) = (imm & 0xF, imm >> 4 & 7, imm >> 8 & 3);
    let message_name = match notice {
        2 => "MSG_GS".into(),
        3 => "MSG_GS_DONE".into(),
        7 => "MSG_ORDERED_PS_DONE".into(),
        9 => "MSG_GS_ALLOC_REQ".into(),
        _ => notice.to_string(),
    };
    let operation_name = ["GS_OP_NOP", "GS_OP_CUT", "GS_OP_EMIT", "GS_OP_EMIT_CUT"]
        .get(usize::from(operation))
        .map_or(operation.to_string(), |value| value.to_string());
    if notice == 3 && operation == 0 {
        format!("sendmsg({message_name}, {operation_name})")
    } else {
        format!("sendmsg({message_name}, {operation_name}, {stream})")
    }
}

fn buffer_format(format: u8) -> String {
    const NAMES: [&str; 78] = [
        "INVALID",
        "8_UNORM",
        "8_SNORM",
        "8_USCALED",
        "8_SSCALED",
        "8_UINT",
        "8_SINT",
        "16_UNORM",
        "16_SNORM",
        "16_USCALED",
        "16_SSCALED",
        "16_UINT",
        "16_SINT",
        "16_FLOAT",
        "8_8_UNORM",
        "8_8_SNORM",
        "8_8_USCALED",
        "8_8_SSCALED",
        "8_8_UINT",
        "8_8_SINT",
        "32_UINT",
        "32_SINT",
        "32_FLOAT",
        "16_16_UNORM",
        "16_16_SNORM",
        "16_16_USCALED",
        "16_16_SSCALED",
        "16_16_UINT",
        "16_16_SINT",
        "16_16_FLOAT",
        "10_11_11_UNORM",
        "10_11_11_SNORM",
        "10_11_11_USCALED",
        "10_11_11_SSCALED",
        "10_11_11_UINT",
        "10_11_11_SINT",
        "10_11_11_FLOAT",
        "11_11_10_UNORM",
        "11_11_10_SNORM",
        "11_11_10_USCALED",
        "11_11_10_SSCALED",
        "11_11_10_UINT",
        "11_11_10_SINT",
        "11_11_10_FLOAT",
        "10_10_10_2_UNORM",
        "10_10_10_2_SNORM",
        "10_10_10_2_USCALED",
        "10_10_10_2_SSCALED",
        "10_10_10_2_UINT",
        "10_10_10_2_SINT",
        "2_10_10_10_UNORM",
        "2_10_10_10_SNORM",
        "2_10_10_10_USCALED",
        "2_10_10_10_SSCALED",
        "2_10_10_10_UINT",
        "2_10_10_10_SINT",
        "8_8_8_8_UNORM",
        "8_8_8_8_SNORM",
        "8_8_8_8_USCALED",
        "8_8_8_8_SSCALED",
        "8_8_8_8_UINT",
        "8_8_8_8_SINT",
        "32_32_UINT",
        "32_32_SINT",
        "32_32_FLOAT",
        "16_16_16_16_UNORM",
        "16_16_16_16_SNORM",
        "16_16_16_16_USCALED",
        "16_16_16_16_SSCALED",
        "16_16_16_16_UINT",
        "16_16_16_16_SINT",
        "16_16_16_16_FLOAT",
        "32_32_32_UINT",
        "32_32_32_SINT",
        "32_32_32_FLOAT",
        "32_32_32_32_UINT",
        "32_32_32_32_SINT",
        "32_32_32_32_FLOAT",
    ];
    NAMES
        .get(usize::from(format))
        .map_or(format!("{format}"), |name| format!("BUF_FMT_{name}"))
}

fn valu(name: &str, this_valu: &Valu, encoding: Encoding) -> String {
    let bit = |bit_mask: u8, number: usize| bit_mask >> number & 1 != 0;
    let mix = name.starts_with("v_fma_mix");
    let source = |number: usize| {
        let o = this_valu.src[number];
        let mut s = o.to_string();
        if let Some(sdwa) = this_valu.sdwa
            && bit(sdwa.sext, number)
        {
            s = format!("sext({s})");
        }
        if encoding == Encoding::Vop3p {
            if mix {
                if bit(this_valu.opsel_hi, number) {
                    s = format!(
                        "{}({s})",
                        if bit(this_valu.opsel, number) {
                            "sel_hi"
                        } else {
                            "sel_lo"
                        }
                    );
                }
                if bit(this_valu.neg_hi, number) {
                    s = format!("abs({s})");
                }
                if bit(this_valu.neg, number) {
                    s = format!("-{s}");
                }
            } else {
                if bit(this_valu.neg, number) && bit(this_valu.neg_hi, number) {
                    s = format!("-{s}");
                }
                match (
                    bit(this_valu.opsel, number),
                    bit(this_valu.opsel_hi, number),
                ) {
                    (false, true) => {}
                    (false, false) => s = format!("sel_lo({s})"),
                    (true, true) => s = format!("sel_hi({s})"),
                    (true, false) => s = format!("sel_hi_lo({s})"),
                }
            }
        } else {
            if bit(this_valu.abs, number) {
                s = format!("abs({s})");
            }
            if bit(this_valu.neg, number) {
                s = format!("-{s}");
            }
            // v_permlane*: the opsel bits are fi and bound_ctrl.
            if bit(this_valu.opsel, number) && !name.starts_with("v_permlane") {
                s = format!("sel_hi({s})");
            }
        }
        s
    };
    let mut operations: Vec<String> = this_valu
        .dst
        .iter()
        .chain(&this_valu.carry)
        .map(|item| item.to_string())
        .collect();
    let mut order: Vec<usize> = (0..this_valu.src.len()).collect();
    if name.starts_with("v_interp_") && order.len() > 1 {
        // dst, i/j, attribute, then the p1 result for p2.
        order.swap(0, 1);
    }
    operations.extend(order.into_iter().map(source));
    let mut output = operations.join(", ");
    let mut suffix = |contents: &str| {
        output.push(' ');
        output.push_str(contents);
    };
    if let Some(Operand::Attr { high: true, .. }) = this_valu.src.first() {
        suffix("high");
    }
    let omod = ["", "mul:2", "mul:4", "div:2"][usize::from(this_valu.omod & 3)];
    if name.starts_with("v_permlane") {
        if this_valu.opsel & 1 != 0 {
            suffix("fi:1");
        }
        if this_valu.opsel & 2 != 0 {
            suffix("bound_ctrl:1");
        }
    }
    if let Some(sdwa) = this_valu.sdwa {
        if this_valu.clamp {
            suffix("clamp");
        }
        if !omod.is_empty() {
            suffix(omod);
        }
        let sel = [
            "BYTE_0", "BYTE_1", "BYTE_2", "BYTE_3", "WORD_0", "WORD_1", "DWORD", "?",
        ];
        if sdwa.dst_sel != 6 {
            suffix(&format!("dst_sel:{}", sel[usize::from(sdwa.dst_sel & 7)]));
        }
        if sdwa.dst_unused != 0 {
            let unused = ["UNUSED_PAD", "UNUSED_SEXT", "UNUSED_PRESERVE", "?"];
            suffix(&format!(
                "dst_unused:{}",
                unused[usize::from(sdwa.dst_unused & 3)]
            ));
        }
        for (index, s) in sdwa.src_sel.iter().enumerate() {
            if *s != 6 {
                suffix(&format!("src{index}_sel:{}", sel[usize::from(s & 7)]));
            }
        }
    } else {
        if !omod.is_empty() {
            suffix(omod);
        }
        if this_valu.clamp {
            suffix("clamp");
        }
    }
    match this_valu.dpp {
        Some(Dpp::Row {
            ctrl: control,
            row_mask,
            bank_mask,
            bound_ctrl: bound_control,
            fi,
        }) => {
            suffix(&match control {
                0x000..=0x0FF => format!(
                    "quad_perm:[{},{},{},{}]",
                    control & 3,
                    control >> 2 & 3,
                    control >> 4 & 3,
                    control >> 6 & 3
                ),
                0x101..=0x10F => format!("row_shl:{}", control & 0xF),
                0x111..=0x11F => format!("row_shr:{}", control & 0xF),
                0x121..=0x12F => format!("row_ror:{}", control & 0xF),
                0x140 => "row_mirror".into(),
                0x141 => "row_half_mirror".into(),
                0x150..=0x15F => format!("row_share:{}", control & 0xF),
                0x160..=0x16F => format!("row_xmask:{}", control & 0xF),
                _ => format!("dpp_ctrl:0x{control:x}"),
            });
            if row_mask != 0xF {
                suffix(&format!("row_mask:0x{row_mask:x}"));
            }
            if bank_mask != 0xF {
                suffix(&format!("bank_mask:0x{bank_mask:x}"));
            }
            if bound_control {
                suffix("bound_ctrl:1");
            }
            if fi {
                suffix("fi:1");
            }
        }
        Some(Dpp::Lanes { sel, fi }) => {
            let lanes: Vec<String> = (0..8)
                .map(|index| (sel >> (3 * index) & 7).to_string())
                .collect();
            suffix(&format!("dpp8:[{}]", lanes.join(",")));
            if fi {
                suffix("fi:1");
            }
        }
        None => {}
    }
    output
}
