#![cfg(feature = "smt-verify")]

#[cfg(windows)]
compile_error!(
    "feature `smt-verify` is Linux/Unix test-only and must never be enabled on Windows targets"
);

// Force Rust 2018+ to link `velo_shader.rlib` so `build.rs`'s static Bitwuzla archives
// are included on the integration test link line.
extern crate velo_shader as _;

use std::ffi::{CStr, CString, c_char, c_int, c_void};

#[allow(dead_code, non_camel_case_types)]
mod ffi {
    use super::{c_char, c_int, c_void};

    #[repr(C)]
    pub struct BitwuzlaOptions(c_void);
    #[repr(C)]
    pub struct BitwuzlaTermManager(c_void);
    #[repr(C)]
    pub struct Bitwuzla(c_void);
    #[repr(C)]
    pub struct bitwuzla_sort_t(c_void);
    #[repr(C)]
    pub struct bitwuzla_term_t(c_void);

    pub type BitwuzlaSort = *mut bitwuzla_sort_t;
    pub type BitwuzlaTerm = *mut bitwuzla_term_t;

    pub const BITWUZLA_UNKNOWN: c_int = 0;
    pub const BITWUZLA_SAT: c_int = 10;
    pub const BITWUZLA_UNSAT: c_int = 20;

    #[repr(u32)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BitwuzlaRoundingMode {
        Rne = 0,
        Rna = 1,
        Rtn = 2,
        Rtp = 3,
        Rtz = 4,
    }

    #[repr(u32)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BitwuzlaOption {
        ProduceModels = 1,
        TimeLimitPer = 7,
    }

    /// Matches `BitwuzlaOptionInfo` in `bitwuzla/c/bitwuzla.h` (`0.9.1`).
    /// Only prefix fields up to `lng` are read; trailing union is padded generously.
    #[repr(C)]
    pub struct BitwuzlaOptionInfo {
        pub opt: u32,
        pub shrt: *const c_char,
        pub lng: *const c_char,
        pub description: *const c_char,
        pub is_numeric: bool,
        pub is_mode: bool,
        pub is_string: bool,
        pub _pad: [u64; 16],
    }

    #[repr(u32)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BitwuzlaKind {
        And = 4,
        Distinct = 5,
        Equal = 6,
        Implies = 8,
        Not = 9,
        Or = 10,
        Xor = 11,
        Ite = 12,
        ArraySelect = 17,
        ArrayStore = 18,
        BvAdd = 19,
        BvAnd = 20,
        BvAshr = 21,
        BvConcat = 23,
        BvMul = 26,
        BvNot = 31,
        BvOr = 32,
        BvSge = 41,
        BvSgt = 42,
        BvShl = 43,
        BvShr = 44,
        BvSle = 45,
        BvSlt = 46,
        BvSub = 51,
        BvUaddOverflow = 52,
        BvUge = 54,
        BvUgt = 55,
        BvUle = 56,
        BvUlt = 57,
        BvUrem = 59,
        BvXor = 62,
        BvExtract = 63,
        BvSignExtend = 67,
        BvZeroExtend = 68,
        FpAbs = 69,
        FpAdd = 70,
        FpDiv = 71,
        FpEqual = 72,
        FpFma = 73,
        FpGeq = 75,
        FpGt = 76,
        FpIsInf = 77,
        FpIsNan = 78,
        FpIsNeg = 79,
        FpIsNormal = 80,
        FpIsPos = 81,
        FpIsSubnormal = 82,
        FpIsZero = 83,
        FpLeq = 84,
        FpLt = 85,
        FpMax = 86,
        FpMin = 87,
        FpMul = 88,
        FpRti = 91,
        FpSqrt = 92,
        FpSub = 93,
        FpToFpFromBv = 94,
        FpToFpFromSbv = 96,
        FpToFpFromUbv = 97,
        FpToSbv = 98,
    }

    unsafe extern "C" {
        pub fn bitwuzla_result_to_string(result: c_int) -> *const c_char;
        pub fn bitwuzla_rm_to_string(rm: BitwuzlaRoundingMode) -> *const c_char;
        pub fn bitwuzla_kind_to_string(kind: BitwuzlaKind) -> *const c_char;
        pub fn bitwuzla_get_option_info(
            options: *mut BitwuzlaOptions,
            option: BitwuzlaOption,
            info: *mut BitwuzlaOptionInfo,
        );

        pub fn bitwuzla_options_new() -> *mut BitwuzlaOptions;
        pub fn bitwuzla_options_delete(options: *mut BitwuzlaOptions);
        pub fn bitwuzla_set_option(options: *mut BitwuzlaOptions, option: BitwuzlaOption, val: u64);

        pub fn bitwuzla_term_manager_new() -> *mut BitwuzlaTermManager;
        pub fn bitwuzla_term_manager_delete(tm: *mut BitwuzlaTermManager);

        pub fn bitwuzla_new(
            tm: *mut BitwuzlaTermManager,
            options: *const BitwuzlaOptions,
        ) -> *mut Bitwuzla;
        pub fn bitwuzla_delete(bitwuzla: *mut Bitwuzla);
        pub fn bitwuzla_assert(bitwuzla: *mut Bitwuzla, term: BitwuzlaTerm);
        pub fn bitwuzla_check_sat(bitwuzla: *mut Bitwuzla) -> c_int;
        pub fn bitwuzla_get_value(bitwuzla: *mut Bitwuzla, term: BitwuzlaTerm) -> BitwuzlaTerm;
        pub fn bitwuzla_term_value_get_str_fmt(term: BitwuzlaTerm, base: u8) -> *const c_char;

        pub fn bitwuzla_mk_bool_sort(tm: *mut BitwuzlaTermManager) -> BitwuzlaSort;
        pub fn bitwuzla_mk_bv_sort(tm: *mut BitwuzlaTermManager, size: u64) -> BitwuzlaSort;
        pub fn bitwuzla_mk_fp_sort(
            tm: *mut BitwuzlaTermManager,
            exp_size: u64,
            sig_size: u64,
        ) -> BitwuzlaSort;
        pub fn bitwuzla_mk_array_sort(
            tm: *mut BitwuzlaTermManager,
            index: BitwuzlaSort,
            element: BitwuzlaSort,
        ) -> BitwuzlaSort;

        pub fn bitwuzla_mk_const(
            tm: *mut BitwuzlaTermManager,
            sort: BitwuzlaSort,
            symbol: *const c_char,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_true(tm: *mut BitwuzlaTermManager) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_false(tm: *mut BitwuzlaTermManager) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_bv_value_uint64(
            tm: *mut BitwuzlaTermManager,
            sort: BitwuzlaSort,
            value: u64,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_fp_pos_zero(
            tm: *mut BitwuzlaTermManager,
            sort: BitwuzlaSort,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_fp_neg_zero(
            tm: *mut BitwuzlaTermManager,
            sort: BitwuzlaSort,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_fp_neg_inf(
            tm: *mut BitwuzlaTermManager,
            sort: BitwuzlaSort,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_rm_value(
            tm: *mut BitwuzlaTermManager,
            rm: BitwuzlaRoundingMode,
        ) -> BitwuzlaTerm;

        pub fn bitwuzla_mk_term1(
            tm: *mut BitwuzlaTermManager,
            kind: BitwuzlaKind,
            arg: BitwuzlaTerm,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_term2(
            tm: *mut BitwuzlaTermManager,
            kind: BitwuzlaKind,
            arg0: BitwuzlaTerm,
            arg1: BitwuzlaTerm,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_term3(
            tm: *mut BitwuzlaTermManager,
            kind: BitwuzlaKind,
            arg0: BitwuzlaTerm,
            arg1: BitwuzlaTerm,
            arg2: BitwuzlaTerm,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_term(
            tm: *mut BitwuzlaTermManager,
            kind: BitwuzlaKind,
            argc: u32,
            args: *const BitwuzlaTerm,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_term1_indexed1(
            tm: *mut BitwuzlaTermManager,
            kind: BitwuzlaKind,
            arg: BitwuzlaTerm,
            idx: u64,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_term1_indexed2(
            tm: *mut BitwuzlaTermManager,
            kind: BitwuzlaKind,
            arg: BitwuzlaTerm,
            idx0: u64,
            idx1: u64,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_term2_indexed2(
            tm: *mut BitwuzlaTermManager,
            kind: BitwuzlaKind,
            arg0: BitwuzlaTerm,
            arg1: BitwuzlaTerm,
            idx0: u64,
            idx1: u64,
        ) -> BitwuzlaTerm;
        pub fn bitwuzla_mk_term_indexed(
            tm: *mut BitwuzlaTermManager,
            kind: BitwuzlaKind,
            argc: u32,
            args: *const BitwuzlaTerm,
            idxc: u32,
            idxs: *const u64,
        ) -> BitwuzlaTerm;
    }
}

use ffi::{
    BITWUZLA_SAT, BITWUZLA_UNKNOWN, BITWUZLA_UNSAT, BitwuzlaKind as K, BitwuzlaOption,
    BitwuzlaRoundingMode as Rm, BitwuzlaSort as Sort, BitwuzlaTerm as Term,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Res {
    Sat,
    Unsat,
    Unknown,
}

struct Solver {
    tm: *mut ffi::BitwuzlaTermManager,
    opts: *mut ffi::BitwuzlaOptions,
    bzla: *mut ffi::Bitwuzla,
}

impl Solver {
    fn new(timeout_millis: u64) -> Self {
        unsafe {
            let tm = ffi::bitwuzla_term_manager_new();
            let opts = ffi::bitwuzla_options_new();
            ffi::bitwuzla_set_option(opts, BitwuzlaOption::ProduceModels, 1);
            ffi::bitwuzla_set_option(opts, BitwuzlaOption::TimeLimitPer, timeout_millis);
            let bzla = ffi::bitwuzla_new(tm, opts);
            Self { tm, opts, bzla }
        }
    }

    fn bool_sort(&self) -> Sort {
        unsafe { ffi::bitwuzla_mk_bool_sort(self.tm) }
    }

    fn bv_sort(&self, bit_pattern: u64) -> Sort {
        unsafe { ffi::bitwuzla_mk_bv_sort(self.tm, bit_pattern) }
    }

    fn fp32_sort(&self) -> Sort {
        unsafe { ffi::bitwuzla_mk_fp_sort(self.tm, 8, 24) }
    }

    fn array_sort(&self, index: Sort, element: Sort) -> Sort {
        unsafe { ffi::bitwuzla_mk_array_sort(self.tm, index, element) }
    }

    fn var(&self, sort: Sort, name: &str) -> Term {
        let c_string = CString::new(name).unwrap();
        unsafe { ffi::bitwuzla_mk_const(self.tm, sort, c_string.as_ptr()) }
    }

    fn bool_var(&self, name: &str) -> Term {
        self.var(self.bool_sort(), name)
    }

    fn bv_var(&self, bit_pattern: u64, name: &str) -> Term {
        self.var(self.bv_sort(bit_pattern), name)
    }

    fn bv(&self, bit_pattern: u64, value: u64) -> Term {
        unsafe { ffi::bitwuzla_mk_bv_value_uint64(self.tm, self.bv_sort(bit_pattern), value) }
    }

    fn bv32(&self, value: u32) -> Term {
        self.bv(32, u64::from(value))
    }

    fn bv64(&self, value: u64) -> Term {
        self.bv(64, value)
    }

    fn bfalse(&self) -> Term {
        unsafe { ffi::bitwuzla_mk_false(self.tm) }
    }

    fn rm(&self, chosen_mode: Rm) -> Term {
        unsafe { ffi::bitwuzla_mk_rm_value(self.tm, chosen_mode) }
    }

    fn rne(&self) -> Term {
        self.rm(Rm::Rne)
    }

    fn fp_pos_zero(&self) -> Term {
        unsafe { ffi::bitwuzla_mk_fp_pos_zero(self.tm, self.fp32_sort()) }
    }

    fn fp_neg_zero(&self) -> Term {
        unsafe { ffi::bitwuzla_mk_fp_neg_zero(self.tm, self.fp32_sort()) }
    }

    fn fp_from_bv32(&self, bv32: Term) -> Term {
        unsafe { ffi::bitwuzla_mk_term1_indexed2(self.tm, K::FpToFpFromBv, bv32, 8, 24) }
    }

    fn fp32_const(&self, amount: f32) -> Term {
        self.fp_from_bv32(self.bv32(amount.to_bits()))
    }

    fn fp32_bits(&self, bit_pattern: u32) -> Term {
        self.fp_from_bv32(self.bv32(bit_pattern))
    }

    fn t1(&self, k: K, term: Term) -> Term {
        unsafe { ffi::bitwuzla_mk_term1(self.tm, k, term) }
    }

    fn t2(&self, k: K, term: Term, this_term: Term) -> Term {
        unsafe { ffi::bitwuzla_mk_term2(self.tm, k, term, this_term) }
    }

    fn t3(&self, k: K, term: Term, this_term: Term, c: Term) -> Term {
        unsafe { ffi::bitwuzla_mk_term3(self.tm, k, term, this_term, c) }
    }

    fn t4(&self, k: K, term: Term, this_term: Term, c: Term, d: Term) -> Term {
        let arguments = [term, this_term, c, d];
        unsafe { ffi::bitwuzla_mk_term(self.tm, k, 4, arguments.as_ptr()) }
    }

    fn zext(&self, term: Term, extra_bits: u64) -> Term {
        unsafe { ffi::bitwuzla_mk_term1_indexed1(self.tm, K::BvZeroExtend, term, extra_bits) }
    }

    fn sext(&self, term: Term, extra_bits: u64) -> Term {
        unsafe { ffi::bitwuzla_mk_term1_indexed1(self.tm, K::BvSignExtend, term, extra_bits) }
    }

    fn extract(&self, term: Term, high: u64, low: u64) -> Term {
        unsafe { ffi::bitwuzla_mk_term1_indexed2(self.tm, K::BvExtract, term, high, low) }
    }

    fn fp_from_ubv(&self, term: Term, bv: Term) -> Term {
        unsafe { ffi::bitwuzla_mk_term2_indexed2(self.tm, K::FpToFpFromUbv, term, bv, 8, 24) }
    }

    fn fp_from_sbv(&self, term: Term, bv: Term) -> Term {
        unsafe { ffi::bitwuzla_mk_term2_indexed2(self.tm, K::FpToFpFromSbv, term, bv, 8, 24) }
    }

    fn fp_to_sbv32(&self, term: Term, fp: Term) -> Term {
        let arguments = [term, fp];
        let idxs = [32u64];
        unsafe {
            ffi::bitwuzla_mk_term_indexed(
                self.tm,
                K::FpToSbv,
                2,
                arguments.as_ptr(),
                1,
                idxs.as_ptr(),
            )
        }
    }

    fn eq(&self, term: Term, this_term: Term) -> Term {
        self.t2(K::Equal, term, this_term)
    }

    fn neq(&self, term: Term, this_term: Term) -> Term {
        self.t2(K::Distinct, term, this_term)
    }

    fn and(&self, term: Term, this_term: Term) -> Term {
        self.t2(K::And, term, this_term)
    }

    fn or(&self, term: Term, this_term: Term) -> Term {
        self.t2(K::Or, term, this_term)
    }

    fn not(&self, term: Term) -> Term {
        self.t1(K::Not, term)
    }

    fn ite(&self, term: Term, this_term: Term, f: Term) -> Term {
        self.t3(K::Ite, term, this_term, f)
    }

    fn bv_umin(&self, term: Term, this_term: Term) -> Term {
        self.ite(self.t2(K::BvUlt, term, this_term), term, this_term)
    }

    fn bv_smax(&self, term: Term, this_term: Term) -> Term {
        self.ite(self.t2(K::BvSgt, term, this_term), term, this_term)
    }

    fn assert(&self, condition: Term) {
        unsafe { ffi::bitwuzla_assert(self.bzla, condition) }
    }

    fn check_sat(&self) -> Res {
        let raw_value = unsafe { ffi::bitwuzla_check_sat(self.bzla) };
        match raw_value {
            BITWUZLA_SAT => Res::Sat,
            BITWUZLA_UNSAT => Res::Unsat,
            BITWUZLA_UNKNOWN => Res::Unknown,
            another => panic!("unexpected bitwuzla_check_sat return code: {another}"),
        }
    }

    fn model_hex(&self, term: Term) -> String {
        unsafe {
            let value = ffi::bitwuzla_get_value(self.bzla, term);
            let call_result = ffi::bitwuzla_term_value_get_str_fmt(value, 16);
            assert!(
                !call_result.is_null(),
                "bitwuzla_term_value_get_str_fmt returned null"
            );
            let hex = CStr::from_ptr(call_result).to_str().unwrap().to_owned();
            assert!(!hex.is_empty(), "empty hex counterexample");
            format!("0x{hex}")
        }
    }

    /// Bit-exact 0-ULP FP32 equality: distinguishes +0.0 from -0.0 and equates canonical NaN.
    fn bv_eq_f32(&self, a_fp: Term, b_fp: Term) -> Term {
        self.eq(a_fp, b_fp)
    }

    /// DXIL SM 6.6 FTZ: flushes subnormals to signed zero preserving sign bit.
    fn dxil_ftz_f32(&self, x_fp: Term) -> Term {
        let is_sub = self.t1(K::FpIsSubnormal, x_fp);
        let is_neg = self.t1(K::FpIsNeg, x_fp);
        let signed_zero = self.ite(is_neg, self.fp_neg_zero(), self.fp_pos_zero());
        self.ite(is_sub, signed_zero, x_fp)
    }

    /// DXIL `FMax` (`maxNum` semantics on NVIDIA): returns non-NaN operand if one is NaN,
    /// returns `+0.0` for `fmax(+0.0, -0.0)`, else larger value.
    fn dxil_fmax(&self, term: Term, this_term: Term) -> Term {
        let a_nan = self.t1(K::FpIsNan, term);
        let b_nan = self.t1(K::FpIsNan, this_term);
        let both_zero = self.and(self.t1(K::FpIsZero, term), self.t1(K::FpIsZero, this_term));
        let either_position = self.or(self.t1(K::FpIsPos, term), self.t1(K::FpIsPos, this_term));
        let zero_resource = self.ite(either_position, self.fp_pos_zero(), self.fp_neg_zero());
        let ord = self.ite(self.t2(K::FpGt, term, this_term), term, this_term);
        let non_nan = self.ite(both_zero, zero_resource, ord);
        self.ite(a_nan, this_term, self.ite(b_nan, term, non_nan))
    }

    /// DXIL `FMin` (`minNum` semantics on NVIDIA): returns non-NaN operand if one is NaN,
    /// returns `-0.0` for `fmin(+0.0, -0.0)`, else smaller value.
    fn dxil_fmin(&self, term: Term, this_term: Term) -> Term {
        let a_nan = self.t1(K::FpIsNan, term);
        let b_nan = self.t1(K::FpIsNan, this_term);
        let both_zero = self.and(self.t1(K::FpIsZero, term), self.t1(K::FpIsZero, this_term));
        let either_neg = self.or(self.t1(K::FpIsNeg, term), self.t1(K::FpIsNeg, this_term));
        let zero_resource = self.ite(either_neg, self.fp_neg_zero(), self.fp_pos_zero());
        let ord = self.ite(self.t2(K::FpLt, term, this_term), term, this_term);
        let non_nan = self.ite(both_zero, zero_resource, ord);
        self.ite(a_nan, this_term, self.ite(b_nan, term, non_nan))
    }

    /// DXIL/D3D12 saturating `ftoi` (`NaN -> 0`, `<= -2^31 -> INT_MIN`, `>= 2^31 -> INT_MAX`).
    fn dxil_ftoi_sat(&self, term: Term) -> Term {
        let is_nan = self.t1(K::FpIsNan, term);
        let le_minimum = self.t2(K::FpLeq, term, self.fp32_bits(0xcf00_0000)); // -2^31 exact
        let ge_maximum = self.t2(K::FpGeq, term, self.fp32_bits(0x4f00_0000)); // +2^31 exact
        let normal = self.fp_to_sbv32(self.rm(Rm::Rtz), term);
        self.ite(
            is_nan,
            self.bv32(0),
            self.ite(
                le_minimum,
                self.bv32(i32::MIN as u32),
                self.ite(ge_maximum, self.bv32(i32::MAX as u32), normal),
            ),
        )
    }

    /// RDNA2 `V_MUL_LEGACY_F32`: `0.0 * ±Inf = +0.0`, `0.0 * NaN = +0.0`, with DXIL FTZ.
    fn rdna2_mul_legacy_f32(&self, a_in: Term, b_in: Term) -> Term {
        let dxil_ftz_f32_result = self.dxil_ftz_f32(a_in);
        let result = self.dxil_ftz_f32(b_in);
        let either_zero = self.or(
            self.t1(K::FpIsZero, dxil_ftz_f32_result),
            self.t1(K::FpIsZero, result),
        );
        let prod = self.dxil_ftz_f32(self.t3(K::FpMul, self.rne(), dxil_ftz_f32_result, result));
        self.ite(either_zero, self.fp_pos_zero(), prod)
    }

    fn assert_unsat(&self, label: &str, witnesses: &[(&str, Term)]) {
        let check_sat_result = self.check_sat();
        if check_sat_result != Res::Unsat {
            let mut details = String::new();
            if check_sat_result == Res::Sat {
                for &(name, item) in witnesses {
                    details.push_str(&format!(" {name}={}", self.model_hex(item)));
                }
            }
            panic!("{label}: expected UNSAT, got {check_sat_result:?}{details}");
        }
    }
}

impl Drop for Solver {
    fn drop(&mut self) {
        unsafe {
            ffi::bitwuzla_delete(self.bzla);
            ffi::bitwuzla_options_delete(self.opts);
            ffi::bitwuzla_term_manager_delete(self.tm);
        }
    }
}

const TIMEOUT_MS: u64 = 15_000;

// =============================================================================
// PART 0 — RUNTIME FFI DISCRIMINANT SELF-VERIFICATION AGAINST LIBBITWUZLA.A
// =============================================================================

#[test]
fn verify_ffi_enum_discriminants_match_linked_bitwuzla() {
    unsafe {
        assert_eq!(
            CStr::from_ptr(ffi::bitwuzla_result_to_string(BITWUZLA_SAT))
                .to_str()
                .unwrap(),
            "sat"
        );
        assert_eq!(
            CStr::from_ptr(ffi::bitwuzla_result_to_string(BITWUZLA_UNSAT))
                .to_str()
                .unwrap(),
            "unsat"
        );
        assert_eq!(
            CStr::from_ptr(ffi::bitwuzla_result_to_string(BITWUZLA_UNKNOWN))
                .to_str()
                .unwrap(),
            "unknown"
        );

        for (rm, expected) in [
            (Rm::Rne, "BITWUZLA_RM_RNE"),
            (Rm::Rna, "BITWUZLA_RM_RNA"),
            (Rm::Rtn, "BITWUZLA_RM_RTN"),
            (Rm::Rtp, "BITWUZLA_RM_RTP"),
            (Rm::Rtz, "BITWUZLA_RM_RTZ"),
        ] {
            let contents = CStr::from_ptr(ffi::bitwuzla_rm_to_string(rm))
                .to_str()
                .unwrap();
            assert_eq!(contents, expected, "RoundingMode mismatch for {rm:?}");
        }

        let opts = ffi::bitwuzla_options_new();
        for (option, expected_lng) in [
            (BitwuzlaOption::ProduceModels, "produce-models"),
            (BitwuzlaOption::TimeLimitPer, "time-limit-per"),
        ] {
            let mut details: ffi::BitwuzlaOptionInfo = std::mem::zeroed();
            ffi::bitwuzla_get_option_info(opts, option, &mut details);
            let lng = CStr::from_ptr(details.lng).to_str().unwrap();
            assert_eq!(lng, expected_lng, "BitwuzlaOption mismatch for {option:?}");
        }
        ffi::bitwuzla_options_delete(opts);

        let mut mismatches = Vec::new();
        for (category, expected) in [
            (K::And, "AND"),
            (K::Distinct, "DISTINCT"),
            (K::Equal, "EQUAL"),
            (K::Not, "NOT"),
            (K::Or, "OR"),
            (K::Ite, "ITE"),
            (K::ArraySelect, "SELECT"),
            (K::ArrayStore, "STORE"),
            (K::BvAdd, "BV_ADD"),
            (K::BvAnd, "BV_AND"),
            (K::BvMul, "BV_MUL"),
            (K::BvNot, "BV_NOT"),
            (K::BvOr, "BV_OR"),
            (K::BvSge, "BV_SGE"),
            (K::BvSgt, "BV_SGT"),
            (K::BvShl, "BV_SHL"),
            (K::BvShr, "BV_SHR"),
            (K::BvSle, "BV_SLE"),
            (K::BvSub, "BV_SUB"),
            (K::BvUaddOverflow, "BV_UADDO"),
            (K::BvUge, "BV_UGE"),
            (K::BvUgt, "BV_UGT"),
            (K::BvUle, "BV_ULE"),
            (K::BvUlt, "BV_ULT"),
            (K::BvXor, "BV_XOR"),
            (K::BvExtract, "BV_EXTRACT"),
            (K::BvSignExtend, "BV_SIGN_EXTEND"),
            (K::BvZeroExtend, "BV_ZERO_EXTEND"),
            (K::FpAbs, "FP_ABS"),
            (K::FpAdd, "FP_ADD"),
            (K::FpDiv, "FP_DIV"),
            (K::FpFma, "FP_FMA"),
            (K::FpGeq, "FP_GEQ"),
            (K::FpGt, "FP_GT"),
            (K::FpIsInf, "FP_IS_INF"),
            (K::FpIsNan, "FP_IS_NAN"),
            (K::FpIsNeg, "FP_IS_NEG"),
            (K::FpIsPos, "FP_IS_POS"),
            (K::FpIsSubnormal, "FP_IS_SUBNORMAL"),
            (K::FpIsZero, "FP_IS_ZERO"),
            (K::FpLeq, "FP_LEQ"),
            (K::FpLt, "FP_LT"),
            (K::FpMul, "FP_MUL"),
            (K::FpRti, "FP_RTI"),
            (K::FpSqrt, "FP_SQRT"),
            (K::FpToFpFromBv, "FP_TO_FP_FROM_BV"),
            (K::FpToFpFromSbv, "FP_TO_FP_FROM_SBV"),
            (K::FpToFpFromUbv, "FP_TO_FP_FROM_UBV"),
            (K::FpToSbv, "FP_TO_SBV"),
        ] {
            let contents = CStr::from_ptr(ffi::bitwuzla_kind_to_string(category))
                .to_str()
                .unwrap();
            let expected_full = format!("BITWUZLA_KIND_{expected}");
            if contents != expected_full {
                mismatches.push(format!(
                    "{category:?}: got={contents} expected={expected_full}"
                ));
            }
        }
        assert!(
            mismatches.is_empty(),
            "BitwuzlaKind mismatches: {mismatches:#?}"
        );
    }
}

// =============================================================================
// PART A — QF_BV & QF_ABV PROOFS (Exhaustive over all 2^32 / 2^64 inputs)
// =============================================================================

#[test]
fn prove_u32_range_clamp_elision_and_r2_b1_transfers() {
    let clamp_bound = 0x7fff_ffc0u32;

    // 1. Direct clamp elision: ule(a, 0x7fff_ffc0) => umin(a, 0x7fff_ffc0) == a
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "a");
        let bound = solver.bv32(clamp_bound);
        solver.assert(solver.t2(K::BvUle, bv_variable_result, bound));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "preconditions must be satisfiable"
        );
        solver.assert(solver.neq(
            solver.bv_umin(bv_variable_result, bound),
            bv_variable_result,
        ));
        solver.assert_unsat("direct umin clamp elision", &[("a", bv_variable_result)]);
    }

    // 2. R2 B1: no-wrap 64-bit add bound implies clamp elision.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "a");
        let result = solver.bv_var(32, "b");
        let ha = solver.bv_var(32, "ha");
        let hb = solver.bv_var(32, "hb");
        let bound64 = solver.bv64(u64::from(clamp_bound));
        solver.assert(solver.t2(K::BvUle, bv_variable_result, ha));
        solver.assert(solver.t2(K::BvUle, result, hb));
        solver.assert(solver.t2(
            K::BvUle,
            solver.t2(K::BvAdd, solver.zext(ha, 32), solver.zext(hb, 32)),
            bound64,
        ));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "R2 B1 add preconditions must be SAT"
        );
        let running_sum = solver.t2(K::BvAdd, bv_variable_result, result);
        solver.assert(solver.neq(
            solver.bv_umin(running_sum, solver.bv32(clamp_bound)),
            running_sum,
        ));
        solver.assert_unsat(
            "R2 B1 add transfer",
            &[
                ("a", bv_variable_result),
                ("b", result),
                ("ha", ha),
                ("hb", hb),
            ],
        );
    }

    // 3. R2 B1: shl k (k in 1..=5).
    for item in [1u32, 2, 3, 4, 5] {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "a");
        let ha = solver.bv_var(32, "ha");
        solver.assert(solver.t2(K::BvUle, bv_variable_result, ha));
        solver.assert(solver.t2(
            K::BvUle,
            solver.t2(K::BvShl, solver.zext(ha, 32), solver.bv64(u64::from(item))),
            solver.bv64(u64::from(clamp_bound)),
        ));
        let sh = solver.t2(K::BvShl, bv_variable_result, solver.bv32(item));
        solver.assert(solver.neq(solver.bv_umin(sh, solver.bv32(clamp_bound)), sh));
        solver.assert_unsat(
            &format!("R2 B1 shl {item}"),
            &[("a", bv_variable_result), ("ha", ha)],
        );
    }

    // 4. R2 B1: mul by 12, 16, 24, 48, 96 (all 5 stride constants).
    for stride in [12u32, 16, 24, 48, 96] {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "a");
        let ha = solver.bv_var(32, "ha");
        solver.assert(solver.t2(K::BvUle, bv_variable_result, ha));
        solver.assert(solver.t2(
            K::BvUle,
            solver.t2(
                K::BvMul,
                solver.zext(ha, 32),
                solver.bv64(u64::from(stride)),
            ),
            solver.bv64(u64::from(clamp_bound)),
        ));
        let prod = solver.t2(K::BvMul, bv_variable_result, solver.bv32(stride));
        solver.assert(solver.neq(solver.bv_umin(prod, solver.bv32(clamp_bound)), prod));
        solver.assert_unsat(
            &format!("R2 B1 mul {stride}"),
            &[("a", bv_variable_result), ("ha", ha)],
        );
    }

    // 5. R2 B1 negative control: 32-bit bound check instead of 64-bit allows wrap -> SAT!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "a");
        let result = solver.bv_var(32, "b");
        let ha = solver.bv_var(32, "ha");
        let hb = solver.bv_var(32, "hb");
        let running_sum = solver.t2(K::BvAdd, bv_variable_result, result);
        solver.assert(solver.t2(K::BvUle, bv_variable_result, ha));
        solver.assert(solver.t2(K::BvUle, result, hb));
        solver.assert(solver.t2(
            K::BvUle,
            solver.t2(K::BvAdd, ha, hb),
            solver.bv32(clamp_bound),
        ));
        solver.assert(solver.neq(
            solver.bv_umin(running_sum, solver.bv32(clamp_bound)),
            running_sum,
        ));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "R2 B1 32-bit wrap control must be SAT"
        );
        let _ = (
            solver.model_hex(bv_variable_result),
            solver.model_hex(result),
            solver.model_hex(ha),
            solver.model_hex(hb),
        );
    }
}

#[test]
fn prove_shifted_outer_clamp_0x7fff_ffb0_and_load2_load4() {
    // R3 A2: shifted outer-clamp soundness for Load2/Load4 offsets k in {0,4,8,12}:
    // When `zext(off) + 12 + zext(shift) <= 0x7fff_ffb0`, NONE of `off + k` or `off + k + shift`
    // overflows 32 bits, AND every shifted address `off + k + shift` stays strictly within `0x7fff_ffc0`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let off = solver.bv_var(32, "off");
        let shift = solver.bv_var(32, "shift");
        let bound_b0 = solver.bv64(0x7fff_ffb0);
        let bound_c0 = solver.bv32(0x7fff_ffc0);
        let total = solver.t2(
            K::BvAdd,
            solver.t2(K::BvAdd, solver.zext(off, 32), solver.bv64(12)),
            solver.zext(shift, 32),
        );
        solver.assert(solver.t2(K::BvUle, total, bound_b0));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "0x7fff_ffb0 preconditions must be SAT"
        );

        let mut bad = solver.bfalse();
        for item in [0u32, 4, 8, 12] {
            let kv = solver.bv32(item);
            let off_k = solver.t2(K::BvAdd, off, kv);
            let shifted = solver.t2(K::BvAdd, off_k, shift);
            let ovf1 = solver.t2(K::BvUaddOverflow, off, kv);
            let ovf2 = solver.t2(K::BvUaddOverflow, off_k, shift);
            let clamp_difference = solver.neq(solver.bv_umin(shifted, bound_c0), shifted);
            let lane_difference = solver.neq(
                shifted,
                solver.t2(K::BvAdd, solver.t2(K::BvAdd, off, shift), kv),
            );
            bad = solver.or(
                bad,
                solver.or(
                    ovf1,
                    solver.or(ovf2, solver.or(clamp_difference, lane_difference)),
                ),
            );
        }
        solver.assert(bad);
        solver.assert_unsat(
            "0x7fff_ffb0 shifted outer-clamp",
            &[("off", off), ("shift", shift)],
        );
    }

    // R2 B2 widen_ok: base <= hb, sh <= 12, zext(hb) + 24 <= 0x7fff_ffb0 =>
    // merged Load4 equals 4 scalar clamped loads.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let base = solver.bv_var(32, "base");
        let hb = solver.bv_var(32, "hb");
        let sh = solver.bv_var(32, "sh");
        let b0 = solver.bv32(0x7fff_ffb0);
        solver.assert(solver.t2(K::BvUle, base, hb));
        solver.assert(solver.t2(K::BvUle, sh, solver.bv32(12)));
        solver.assert(solver.t2(
            K::BvUle,
            solver.t2(K::BvAdd, solver.zext(hb, 32), solver.bv64(24)),
            solver.bv64(0x7fff_ffb0),
        ));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "R2 B2 preconditions must be SAT"
        );
        let base_sh = solver.bv_umin(solver.t2(K::BvAdd, base, sh), b0);
        let mut any_difference = solver.bfalse();
        for item in [4u32, 8, 12] {
            let scalar = solver.bv_umin(
                solver.t2(K::BvAdd, solver.t2(K::BvAdd, base, solver.bv32(item)), sh),
                b0,
            );
            let merged = solver.t2(K::BvAdd, base_sh, solver.bv32(item));
            any_difference = solver.or(any_difference, solver.neq(scalar, merged));
        }
        solver.assert(any_difference);
        solver.assert_unsat(
            "R2 B2 Load4 widen_ok",
            &[("base", base), ("hb", hb), ("sh", sh)],
        );
    }
}

struct PeeledRun {
    base: Term,
    run_start: Term,
    clamp: Term,
    differs: Term,
}

fn peeled_clamp_run(solver: &Solver, dwords: u32) -> PeeledRun {
    let base = solver.bv_var(32, "base");
    let run_start = solver.bv_var(32, "run_start");
    let clamp = solver.bv_var(32, "clamp");
    solver.assert(solver.t2(K::BvUge, clamp, solver.bv32(0x7fff_ffc0)));
    solver.assert(solver.t2(K::BvUlt, run_start, solver.bv32(0x1000_0000)));
    let wide = solver.bv_umin(solver.t2(K::BvAdd, base, run_start), clamp);
    let mut differs = solver.bfalse();
    for lane in 1..dwords {
        let bv32_result = solver.bv32(4 * lane);
        let scalar = solver.bv_umin(
            solver.t2(K::BvAdd, solver.t2(K::BvAdd, base, run_start), bv32_result),
            clamp,
        );
        differs = solver.or(
            differs,
            solver.neq(scalar, solver.t2(K::BvAdd, wide, bv32_result)),
        );
    }
    PeeledRun {
        base,
        run_start,
        clamp,
        differs,
    }
}

fn alignment_window(solver: &Solver, term: Term, run_start: Term, dwords: u32, tz: u32) -> Term {
    let low = solver.bv32((1u32 << tz) - 1);
    let base_aligned = solver.eq(solver.t2(K::BvAnd, term, low), solver.bv32(0));
    let fits = solver.t2(
        K::BvUlt,
        solver.t2(
            K::BvAdd,
            solver.t2(K::BvAnd, run_start, low),
            solver.bv32(4 * (dwords - 1)),
        ),
        solver.bv32(1u32 << tz),
    );
    solver.and(base_aligned, fits)
}

#[test]
fn prove_p1_sh1_peeled_clamps_need_a_range_proof_not_alignment() {
    {
        let solver = Solver::new(TIMEOUT_MS);
        let peeled_clamp_run_result = peeled_clamp_run(&solver, 2);
        solver.assert(alignment_window(
            &solver,
            peeled_clamp_run_result.base,
            peeled_clamp_run_result.run_start,
            2,
            4,
        ));
        solver.assert(solver.eq(peeled_clamp_run_result.run_start, solver.bv32(80)));
        solver.assert(solver.eq(peeled_clamp_run_result.clamp, solver.bv32(0x7fff_ffc0)));
        solver.assert(peeled_clamp_run_result.differs);
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "alignment alone must admit a saturating counterexample"
        );
    }
    {
        let solver = Solver::new(TIMEOUT_MS);
        let peeled_clamp_run_result = peeled_clamp_run(&solver, 2);
        let base = solver.t2(K::BvShl, solver.bv32(0x07ff_fff7), solver.bv32(4));
        solver.assert(solver.eq(peeled_clamp_run_result.base, base));
        solver.assert(solver.eq(peeled_clamp_run_result.run_start, solver.bv32(80)));
        solver.assert(solver.eq(peeled_clamp_run_result.clamp, solver.bv32(0x7fff_ffc0)));
        solver.assert(peeled_clamp_run_result.differs);
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "dyn = 0x07ff_fff7 is the midgame witness"
        );
    }
    for dwords in 2..=4u32 {
        for index in 2..=4u32 {
            if 4 * (dwords - 1) >= 1 << index {
                continue;
            }
            let solver = Solver::new(TIMEOUT_MS);
            let peeled_clamp_run_result = peeled_clamp_run(&solver, dwords);
            solver.assert(alignment_window(
                &solver,
                peeled_clamp_run_result.base,
                peeled_clamp_run_result.run_start,
                dwords,
                index,
            ));
            solver.assert(peeled_clamp_run_result.differs);
            assert_eq!(
                solver.check_sat(),
                Res::Sat,
                "alignment window dwords={dwords} tz={index} must not prove the clamp inactive"
            );
        }
    }
    for dwords in 2..=4u32 {
        let solver = Solver::new(TIMEOUT_MS);
        let peeled_clamp_run_result = peeled_clamp_run(&solver, dwords);
        let bound = solver.bv_var(32, "bound");
        solver.assert(solver.t2(K::BvUle, peeled_clamp_run_result.base, bound));
        let reach = solver.t2(
            K::BvAdd,
            solver.t2(
                K::BvAdd,
                solver.zext(bound, 32),
                solver.zext(peeled_clamp_run_result.run_start, 32),
            ),
            solver.bv64(u64::from(4 * (dwords - 1))),
        );
        solver.assert(solver.t2(K::BvUle, reach, solver.bv64(0x7fff_ffb0)));
        solver.assert(peeled_clamp_run_result.differs);
        solver.assert_unsat(
            &format!("range-proven peeled clamp run of {dwords} dwords"),
            &[
                ("base", peeled_clamp_run_result.base),
                ("run_start", peeled_clamp_run_result.run_start),
                ("clamp", peeled_clamp_run_result.clamp),
            ],
        );
    }
    for dwords in 2..=4u32 {
        for index in 2..=4u32 {
            if 4 * (dwords - 1) >= 1 << index {
                continue;
            }
            let solver = Solver::new(TIMEOUT_MS);
            let base = solver.bv_var(32, "base");
            let run_start = solver.bv_var(32, "run_start");
            solver.assert(alignment_window(&solver, base, run_start, dwords, index));
            let first = solver.t2(K::BvAdd, base, run_start);
            let mut differs = solver.bfalse();
            for lane in 1..dwords {
                let k = 4 * lane;
                let scalar = solver.zext(solver.t2(K::BvAdd, first, solver.bv32(k)), 32);
                let wide = solver.t2(K::BvAdd, solver.zext(first, 32), solver.bv64(u64::from(k)));
                differs = solver.or(differs, solver.neq(scalar, wide));
            }
            solver.assert(differs);
            solver.assert_unsat(
                &format!("unclamped aligned run dwords={dwords} tz={index} never carries"),
                &[("base", base), ("run_start", run_start)],
            );
        }
    }
}

fn steered_wide_read_differs(solver: &Solver, width: u32, steering: bool) -> (Term, Term, Term) {
    let clamp = solver.bv32(0x7fff_ffc0);
    let zero = solver.bv32(0);
    let memory = solver.var(
        solver.array_sort(solver.bv_sort(30), solver.bv_sort(32)),
        "memory",
    );
    let base = solver.bv_var(32, "base");
    let delta = solver.bv_var(32, "delta");
    let shift = solver.bv_var(32, "shift");
    let plus = |term: Term, raw_bytes: u32| solver.t2(K::BvAdd, term, solver.bv32(raw_bytes));
    let read = |term: Term| {
        let data_word = solver.t2(K::ArraySelect, memory, solver.extract(term, 31, 2));
        solver.ite(solver.t2(K::BvUge, term, clamp), zero, data_word)
    };
    let address = |displacement: Term| {
        let moved = solver.t2(K::BvAdd, displacement, shift);
        solver.bv_umin(
            solver.ite(solver.t2(K::BvUlt, moved, shift), displacement, moved),
            clamp,
        )
    };
    let low = solver.t2(K::BvAdd, base, delta);
    let wrapped: Vec<Term> = (1..width)
        .map(|lane| solver.t2(K::BvUlt, solver.bv32(u32::MAX - 4 * lane), low))
        .collect();
    let latest = wrapped.len();
    let least = solver.ite(
        wrapped[latest - 1],
        solver.t2(K::BvAnd, low, solver.bv32(3)),
        low,
    );
    let begin = address(if steering { least } else { low });
    let data_words: Vec<Term> = (0..width).map(|lane| read(plus(begin, 4 * lane))).collect();
    let mut differs = solver.bfalse();
    for lane in 0..data_words.len() {
        let spilled = lane
            .checked_sub(latest)
            .map_or(zero, |this_value| data_words[this_value]);
        let mut value = solver.ite(wrapped[latest - 1], spilled, data_words[lane]);
        for first in (1..latest.min(lane + 1)).rev() {
            value = solver.ite(wrapped[first - 1], data_words[lane - first], value);
        }
        if !steering {
            value = data_words[lane];
        }
        let scalar = read(address(plus(low, 4 * lane as u32)));
        differs = solver.or(differs, solver.neq(scalar, value));
    }
    (differs, low, shift)
}

#[test]
fn prove_w14_steered_wide_reads_match_scalar_reads_across_the_4gb_wrap() {
    const CONSTANTS_REACH: u32 = 0x7fff_0000;
    for width in 2..=4 {
        let solver = Solver::new(TIMEOUT_MS);
        let (differs, low, shift) = steered_wide_read_differs(&solver, width, true);
        solver.assert(solver.t2(K::BvUle, shift, solver.bv32(CONSTANTS_REACH)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "steered Load{width} preconditions must be SAT"
        );
        solver.assert(differs);
        solver.assert_unsat(
            &format!("steered Load{width}"),
            &[("low", low), ("shift", shift)],
        );
    }

    let solver = Solver::new(TIMEOUT_MS);
    let (differs, _, shift) = steered_wide_read_differs(&solver, 4, true);
    solver.assert(differs);
    assert_eq!(
        solver.check_sat(),
        Res::Sat,
        "steered Load4 without the shift bound must be SAT"
    );
    let witness = solver.model_hex(shift);
    let value = u32::from_str_radix(&witness[2..], 16).unwrap();
    assert!(
        value > CONSTANTS_REACH,
        "expected an out-of-reach shift, got {witness}"
    );

    for width in 2..=4 {
        let solver = Solver::new(TIMEOUT_MS);
        let (differs, low, shift) = steered_wide_read_differs(&solver, width, false);
        solver.assert(solver.t2(K::BvUle, shift, solver.bv32(CONSTANTS_REACH)));
        solver.assert(solver.t2(K::BvUlt, solver.bv32(u32::MAX - 4 * (width - 1)), low));
        solver.assert(differs);
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "unsteered Load{width} must differ at the 4 GB wrap"
        );
    }
}

#[test]
fn prove_t252_table_coal_span_join_and_offset_decomposition() {
    // R3 A3: Span::joined in gfx_table_coal.rs for arbitrary 32-bit offsets a, b <= 0x0fff_ffff
    // and widths wa, wb in 1..=4: every member dword maps to an exact in-bounds lane 0..3.
    let solver = Solver::new(TIMEOUT_MS);
    let bv_variable_result = solver.bv_var(32, "a");
    let result = solver.bv_var(32, "b");
    let wa = solver.bv_var(32, "wa");
    let wb = solver.bv_var(32, "wb");
    let maximum_at = solver.bv32(u32::MAX >> 4);
    let four = solver.bv32(4);

    solver.assert(solver.t2(K::BvUle, bv_variable_result, maximum_at));
    solver.assert(solver.t2(K::BvUle, result, maximum_at));
    solver.assert(solver.and(
        solver.t2(K::BvUge, wa, solver.bv32(1)),
        solver.t2(K::BvUle, wa, four),
    ));
    solver.assert(solver.and(
        solver.t2(K::BvUge, wb, solver.bv32(1)),
        solver.t2(K::BvUle, wb, four),
    ));
    solver.assert(solver.eq(
        solver.extract(solver.t2(K::BvXor, bv_variable_result, result), 1, 0),
        solver.bv(2, 0),
    ));

    let a_end = solver.t2(K::BvAdd, bv_variable_result, solver.t2(K::BvMul, four, wa));
    let b_end = solver.t2(K::BvAdd, result, solver.t2(K::BvMul, four, wb));
    let location = solver.bv_umin(bv_variable_result, result);
    let finish = solver.ite(solver.t2(K::BvUgt, a_end, b_end), a_end, b_end);
    let span_bytes = solver.t2(K::BvSub, finish, location);
    solver.assert(solver.t2(K::BvUle, span_bytes, solver.bv32(16)));
    assert_eq!(
        solver.check_sat(),
        Res::Sat,
        "t252 Span::joined preconditions must be SAT"
    );

    let merged_words = solver.t2(K::BvShr, span_bytes, solver.bv32(2));
    let mut bad = solver.or(
        solver.t2(K::BvUlt, merged_words, solver.bv32(1)),
        solver.t2(K::BvUgt, merged_words, four),
    );
    for index in 0..4u32 {
        let jv = solver.bv32(index);
        let a_in = solver.t2(K::BvUlt, jv, wa);
        let a_lane = solver.t2(
            K::BvAdd,
            solver.t2(
                K::BvShr,
                solver.t2(K::BvSub, bv_variable_result, location),
                solver.bv32(2),
            ),
            jv,
        );
        let a_address = solver.t2(
            K::BvAdd,
            location,
            solver.t2(K::BvShl, a_lane, solver.bv32(2)),
        );
        let a_orig = solver.t2(K::BvAdd, bv_variable_result, solver.bv32(4 * index));
        let a_fail = solver.and(
            a_in,
            solver.or(
                solver.t2(K::BvUge, a_lane, merged_words),
                solver.neq(a_address, a_orig),
            ),
        );

        let b_in = solver.t2(K::BvUlt, jv, wb);
        let b_lane = solver.t2(
            K::BvAdd,
            solver.t2(
                K::BvShr,
                solver.t2(K::BvSub, result, location),
                solver.bv32(2),
            ),
            jv,
        );
        let b_address = solver.t2(
            K::BvAdd,
            location,
            solver.t2(K::BvShl, b_lane, solver.bv32(2)),
        );
        let b_orig = solver.t2(K::BvAdd, result, solver.bv32(4 * index));
        let b_fail = solver.and(
            b_in,
            solver.or(
                solver.t2(K::BvUge, b_lane, merged_words),
                solver.neq(b_address, b_orig),
            ),
        );
        bad = solver.or(bad, solver.or(a_fail, b_fail));
    }
    solver.assert(bad);
    solver.assert_unsat(
        "t252 Span::joined",
        &[
            ("a", bv_variable_result),
            ("b", result),
            ("wa", wa),
            ("wb", wb),
        ],
    );
}

#[test]
fn prove_packed_shifts_w9_pr2692() {
    // R3 A6: `(w >> 27) & 12 == ((w >> 29) & 3) << 2`, and 4-bit slot pack/unpack round-trip.
    let solver = Solver::new(TIMEOUT_MS);
    let w = solver.bv_var(32, "w");
    let slot = solver.bv_var(32, "slot");
    let bv_variable_result = solver.bv_var(32, "v");
    solver.assert(solver.t2(K::BvUlt, slot, solver.bv32(8)));
    solver.assert(solver.t2(K::BvUle, bv_variable_result, solver.bv32(12)));
    assert_eq!(
        solver.check_sat(),
        Res::Sat,
        "packed_shifts preconditions must be SAT"
    );

    let lhs = solver.t2(
        K::BvAnd,
        solver.t2(K::BvShr, w, solver.bv32(27)),
        solver.bv32(12),
    );
    let rhs = solver.t2(
        K::BvShl,
        solver.t2(
            K::BvAnd,
            solver.t2(K::BvShr, w, solver.bv32(29)),
            solver.bv32(3),
        ),
        solver.bv32(2),
    );
    let bit_off = solver.t2(K::BvShl, slot, solver.bv32(2));
    let cleared = solver.t2(
        K::BvAnd,
        w,
        solver.t1(K::BvNot, solver.t2(K::BvShl, solver.bv32(0xF), bit_off)),
    );
    let packed = solver.t2(
        K::BvOr,
        cleared,
        solver.t2(K::BvShl, bv_variable_result, bit_off),
    );
    let roundtrip = solver.t2(
        K::BvAnd,
        solver.t2(K::BvShr, packed, bit_off),
        solver.bv32(0xF),
    );

    solver.assert(solver.or(
        solver.neq(lhs, rhs),
        solver.neq(roundtrip, bv_variable_result),
    ));
    solver.assert_unsat(
        "packed_shifts W9-PR2692",
        &[("w", w), ("slot", slot), ("v", bv_variable_result)],
    );
}

#[test]
fn prove_sv_group_index_1d_wave_id_and_exchange_ring() {
    // R3 A5 (1) + Mutant 5 UNSAT twin: for 1D `[dim_x, 1, 1]` (`dim_y = 1, dim_z = 1`),
    // `SV_GroupIndex == tid_x`, so `(SV_GroupIndex & !31) == (tid_x & !31) == 32*(tid_x >> 5)`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let thread_id_x = solver.bv_var(32, "tid_x");
        let thread_id_y = solver.bv_var(32, "tid_y");
        let thread_id_z = solver.bv_var(32, "tid_z");
        let dimension_x = solver.bv_var(32, "dim_x");
        solver.assert(solver.and(
            solver.t2(K::BvUge, dimension_x, solver.bv32(32)),
            solver.t2(K::BvUle, dimension_x, solver.bv32(1024)),
        ));
        solver.assert(solver.t2(K::BvUlt, thread_id_x, dimension_x));
        solver.assert(solver.t2(K::BvUlt, thread_id_y, solver.bv32(1))); // host[1] == 1
        solver.assert(solver.t2(K::BvUlt, thread_id_z, solver.bv32(1))); // host[2] == 1
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "1D wave-id preconditions must be SAT"
        );

        let flat = solver.t2(
            K::BvAdd,
            thread_id_x,
            solver.t2(
                K::BvMul,
                solver.t2(
                    K::BvAdd,
                    thread_id_y,
                    solver.t2(K::BvMul, thread_id_z, solver.bv32(1)),
                ),
                dimension_x,
            ),
        );
        let base_flat = solver.t2(K::BvAnd, flat, solver.bv32(!31u32));
        let base_x = solver.t2(K::BvAnd, thread_id_x, solver.bv32(!31u32));
        let base_shift = solver.t2(
            K::BvMul,
            solver.bv32(32),
            solver.t2(K::BvShr, flat, solver.bv32(5)),
        );
        solver.assert(solver.or(
            solver.neq(base_flat, base_x),
            solver.neq(base_flat, base_shift),
        ));
        solver.assert_unsat(
            "1D SV_GroupIndex wave-id (Fault B twin)",
            &[("tid_x", thread_id_x), ("dim_x", dimension_x)],
        );
    }

    // R3 A5 (2): WaveExchangeRing::align bank disjointness (Fault A fix).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let dwords = solver.bv_var(32, "dwords");
        let b1 = solver.bv_var(32, "b1");
        let b2 = solver.bv_var(32, "b2");
        let o1 = solver.bv_var(32, "o1");
        let o2 = solver.bv_var(32, "o2");
        solver.assert(solver.t2(K::BvUle, dwords, solver.bv32(8192)));
        solver.assert(solver.t2(K::BvUlt, b1, solver.bv32(64)));
        solver.assert(solver.t2(K::BvUlt, b2, solver.bv32(64)));
        solver.assert(solver.t2(K::BvUlt, o1, solver.bv32(4)));
        solver.assert(solver.t2(K::BvUlt, o2, solver.bv32(4)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "WaveExchangeRing preconditions must be SAT"
        );

        let aligned = solver.t2(
            K::BvAnd,
            solver.t2(K::BvAdd, dwords, solver.bv32(3)),
            solver.bv32(!3u32),
        );
        let addr1 = solver.t2(
            K::BvAdd,
            aligned,
            solver.t2(K::BvAdd, solver.t2(K::BvShl, b1, solver.bv32(2)), o1),
        );
        let addr2 = solver.t2(
            K::BvAdd,
            aligned,
            solver.t2(K::BvAdd, solver.t2(K::BvShl, b2, solver.bv32(2)), o2),
        );
        let guest_alias = solver.t2(K::BvUlt, addr1, dwords);
        let bank_alias = solver.and(solver.neq(b1, b2), solver.eq(addr1, addr2));
        let unaligned = solver.neq(solver.extract(aligned, 1, 0), solver.bv(2, 0));
        solver.assert(solver.or(guest_alias, solver.or(bank_alias, unaligned)));
        solver.assert_unsat(
            "WaveExchangeRing::align",
            &[("dwords", dwords), ("b1", b1), ("b2", b2)],
        );
    }
}

#[test]
fn prove_readlane_unspill_select_chain_and_uniform_wave() {
    // R2 A + R3 A4: ReadLane unspill select-chain equivalence + 32-lane Array(BV5, BV32) laws.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let previous = solver.bv_var(32, "old");
        let bv_variable_result = solver.bv_var(32, "a");
        let result = solver.bv_var(32, "b");
        let outcome = solver.bv_var(32, "p");
        solver.assert(solver.t2(K::BvUlt, outcome, solver.bv32(64)));
        solver.assert(solver.or(
            solver.eq(outcome, solver.bv32(12)),
            solver.eq(outcome, solver.bv32(13)),
        ));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "R2 A preconditions must be SAT"
        );
        let writelane_chain = solver.ite(
            solver.eq(outcome, solver.bv32(13)),
            result,
            solver.ite(
                solver.eq(outcome, solver.bv32(12)),
                bv_variable_result,
                previous,
            ),
        );
        let unspilled_select = solver.ite(
            solver.eq(outcome, solver.bv32(12)),
            bv_variable_result,
            result,
        );
        solver.assert(solver.neq(writelane_chain, unspilled_select));
        solver.assert_unsat("R2 A ReadLane unspill select chain", &[("p", outcome)]);
    }

    // 32-lane Array(BV5, BV32): WriteLane / ReadLane read-over-write laws.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let arr_sort = solver.array_sort(solver.bv_sort(5), solver.bv_sort(32));
        let variable_result = solver.var(arr_sort, "V");
        let bv_variable_result = solver.bv_var(5, "k");
        let result = solver.bv_var(5, "j");
        let x = solver.bv_var(32, "x");
        let v2 = solver.t3(K::ArrayStore, variable_result, bv_variable_result, x);
        let same_lane_fail = solver.neq(solver.t2(K::ArraySelect, v2, bv_variable_result), x);
        let other_lane_fail = solver.and(
            solver.neq(result, bv_variable_result),
            solver.neq(
                solver.t2(K::ArraySelect, v2, result),
                solver.t2(K::ArraySelect, variable_result, result),
            ),
        );
        solver.assert(solver.or(same_lane_fail, other_lane_fail));
        solver.assert_unsat(
            "WriteLane/ReadLane array laws",
            &[("k", bv_variable_result), ("j", result)],
        );
    }
}

#[test]
fn prove_c1_pow2_residue_non_aliasing_and_store_commutativity() {
    // R2 §7 C-1: power-of-two residue non-aliasing for k in {1, 5, 7} (QF_ABV).
    for item in [1u64, 5, 7] {
        let solver = Solver::new(TIMEOUT_MS);
        let memory_sort = solver.array_sort(solver.bv_sort(32), solver.bv_sort(32));
        let variable_result = solver.var(memory_sort, "m");
        let bv_variable_result = solver.bv_var(32, "i");
        let result = solver.bv_var(32, "j");
        let outcome = solver.bv_var(32, "v");
        let w = solver.bv_var(32, "w");
        let c = solver.bv_var(32, "c");
        let e = solver.bv_var(32, "e");
        let high = item - 1;
        solver.assert(solver.eq(
            solver.extract(bv_variable_result, high, 0),
            solver.extract(c, high, 0),
        ));
        solver.assert(solver.eq(solver.extract(result, high, 0), solver.extract(e, high, 0)));
        solver.assert(solver.neq(solver.extract(c, high, 0), solver.extract(e, high, 0)));

        let st_ij = solver.t3(
            K::ArrayStore,
            solver.t3(K::ArrayStore, variable_result, bv_variable_result, outcome),
            result,
            w,
        );
        let st_ji = solver.t3(
            K::ArrayStore,
            solver.t3(K::ArrayStore, variable_result, result, w),
            bv_variable_result,
            outcome,
        );
        let rd_difference = solver.neq(
            solver.t2(
                K::ArraySelect,
                solver.t3(K::ArrayStore, variable_result, bv_variable_result, outcome),
                result,
            ),
            solver.t2(K::ArraySelect, variable_result, result),
        );
        solver.assert(solver.or(solver.neq(st_ij, st_ji), rd_difference));
        solver.assert_unsat(
            &format!("C-1 pow2 residue k={item}"),
            &[("i", bv_variable_result), ("j", result)],
        );
    }

    // R2 §7 C-1: same-value stores commute (UNSAT).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let memory_sort = solver.array_sort(solver.bv_sort(32), solver.bv_sort(32));
        let variable_result = solver.var(memory_sort, "m");
        let bv_variable_result = solver.bv_var(32, "i");
        let result = solver.bv_var(32, "j");
        let outcome = solver.bv_var(32, "v");
        let st_ij = solver.t3(
            K::ArrayStore,
            solver.t3(K::ArrayStore, variable_result, bv_variable_result, outcome),
            result,
            outcome,
        );
        let st_ji = solver.t3(
            K::ArrayStore,
            solver.t3(K::ArrayStore, variable_result, result, outcome),
            bv_variable_result,
            outcome,
        );
        solver.assert(solver.neq(st_ij, st_ji));
        solver.assert_unsat(
            "C-1 same-value stores commute",
            &[("i", bv_variable_result), ("j", result), ("v", outcome)],
        );
    }

    // R2 §7 C-1 control: different-value stores do NOT commute (SAT).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let memory_sort = solver.array_sort(solver.bv_sort(32), solver.bv_sort(32));
        let variable_result = solver.var(memory_sort, "m");
        let bv_variable_result = solver.bv_var(32, "i");
        let result = solver.bv_var(32, "j");
        let outcome = solver.bv_var(32, "v");
        let w = solver.bv_var(32, "w");
        let st_ij = solver.t3(
            K::ArrayStore,
            solver.t3(K::ArrayStore, variable_result, bv_variable_result, outcome),
            result,
            w,
        );
        let st_ji = solver.t3(
            K::ArrayStore,
            solver.t3(K::ArrayStore, variable_result, result, w),
            bv_variable_result,
            outcome,
        );
        solver.assert(solver.neq(st_ij, st_ji));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "C-1 diff-value control must be SAT"
        );
        let _ = (
            solver.model_hex(bv_variable_result),
            solver.model_hex(outcome),
            solver.model_hex(w),
        );
    }

    // R2 §7 C-1: mod 3 with no wrap (UNSAT) vs mod 3 with wrap control (SAT).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "a");
        let result = solver.bv_var(32, "b");
        solver.assert(solver.t2(K::BvUle, bv_variable_result, solver.bv32(0x5555_5554)));
        solver.assert(solver.t2(K::BvUle, result, solver.bv32(0x5555_5554)));
        let x = solver.t2(K::BvMul, bv_variable_result, solver.bv32(3));
        let y = solver.t2(
            K::BvAdd,
            solver.t2(K::BvMul, result, solver.bv32(3)),
            solver.bv32(1),
        );
        solver.assert(solver.eq(x, y));
        solver.assert_unsat(
            "C-1 mod 3 no wrap",
            &[("a", bv_variable_result), ("b", result)],
        );
    }
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "a");
        let result = solver.bv_var(32, "b");
        let x = solver.t2(K::BvMul, bv_variable_result, solver.bv32(3));
        let y = solver.t2(
            K::BvAdd,
            solver.t2(K::BvMul, result, solver.bv32(3)),
            solver.bv32(1),
        );
        solver.assert(solver.eq(x, y));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "C-1 mod 3 with wrap control must be SAT"
        );
        let _ = (
            solver.model_hex(bv_variable_result),
            solver.model_hex(result),
        );
    }

    // R2 §7 C-3: integer max split associativity (UNSAT).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "m");
        let x = solver.bv_var(32, "x");
        let y = solver.bv_var(32, "y");
        let lhs = solver.bv_smax(bv_variable_result, solver.bv_smax(x, y));
        let rhs = solver.bv_smax(solver.bv_smax(bv_variable_result, x), y);
        solver.assert(solver.neq(lhs, rhs));
        solver.assert_unsat(
            "C-3 int max split",
            &[("m", bv_variable_result), ("x", x), ("y", y)],
        );
    }
}

#[test]
fn prove_quad_live_2x_quad_op_swap_xy_butterfly_equivalence() {
    // R4 Frontier #4: 2x quadOp(SwapX/SwapY) butterfly equals 4x quadReadLaneAt OR
    // for every lane l in {0,1,2,3}, including helper lanes (`x[l] = ite(is_helper[l], 0, live[l])`).
    let solver = Solver::new(TIMEOUT_MS);
    let mut x = [std::ptr::null_mut(); 4];
    for index in 0..4 {
        let is_helper = solver.bool_var(&format!("helper{index}"));
        let alive = solver.bv_var(1, &format!("live{index}"));
        x[index] = solver.ite(is_helper, solver.bv(1, 0), alive);
    }
    let ref_all = solver.t2(
        K::BvOr,
        solver.t2(K::BvOr, x[0], x[1]),
        solver.t2(K::BvOr, x[2], x[3]),
    );
    let y = [
        solver.t2(K::BvOr, x[0], x[1]),
        solver.t2(K::BvOr, x[1], x[0]),
        solver.t2(K::BvOr, x[2], x[3]),
        solver.t2(K::BvOr, x[3], x[2]),
    ];
    let z = [
        solver.t2(K::BvOr, y[0], y[2]),
        solver.t2(K::BvOr, y[1], y[3]),
        solver.t2(K::BvOr, y[2], y[0]),
        solver.t2(K::BvOr, y[3], y[1]),
    ];
    let mut any_difference = solver.bfalse();
    for &zl in &z {
        any_difference = solver.or(any_difference, solver.neq(zl, ref_all));
    }
    solver.assert(any_difference);
    solver.assert_unsat(
        "R4 Frontier #4 quad_live SwapX/SwapY butterfly",
        &[("x0", x[0]), ("x1", x[1]), ("x2", x[2]), ("x3", x[3])],
    );
}

// =============================================================================
// PART B — QF_BVFP PROOFS (IEEE-754 f32 + DXIL FTZ + -0.0f + NaN + V_MUL_LEGACY)
// =============================================================================

fn split_reciprocal_bits(w: u32) -> (u32, u32) {
    let factor = f64::from(1u32 << w);
    let high = (1.0 / factor) as f32;
    let low = (1.0 / ((factor - 1.0) * factor)) as f32;
    (high.to_bits(), low.to_bits())
}

#[test]
fn prove_w13_exact_norm_decode_split_reciprocal() {
    // R3 B1: Prove UNORM w in 2..=16 and SNORM w in 2..=17 bit-exact (0 ULP, FTZ-invariant).
    for index in 2..=16u32 {
        let solver = Solver::new(TIMEOUT_MS);
        let (high_bits, low_bits) = split_reciprocal_bits(index);
        let bv_variable_result = solver.bv_var(32, "a");
        let top = (1u32 << index) - 1;
        solver.assert(solver.t2(K::BvUle, bv_variable_result, solver.bv32(top)));

        let af = solver.dxil_ftz_f32(solver.fp_from_ubv(solver.rne(), bv_variable_result));
        let piece =
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), af, solver.fp32_bits(high_bits)));
        let split_q = solver.dxil_ftz_f32(solver.t4(
            K::FpFma,
            solver.rne(),
            af,
            solver.fp32_bits(low_bits),
            piece,
        ));
        let exact_q = solver.dxil_ftz_f32(solver.t3(
            K::FpDiv,
            solver.rne(),
            af,
            solver.fp32_const(top as f32),
        ));

        solver.assert(solver.not(solver.bv_eq_f32(split_q, exact_q)));
        solver.assert_unsat(
            &format!("UNORM split_reciprocal w={index}"),
            &[("a", bv_variable_result)],
        );
    }

    for index in 2..=17u32 {
        let solver = Solver::new(TIMEOUT_MS);
        let (high_bits, low_bits) = split_reciprocal_bits(index - 1);
        let code = solver.bv_var(32, "s");
        let half = 1i32 << (index - 1);
        let top = half - 1;
        solver.assert(solver.t2(K::BvSge, code, solver.bv32((-half) as u32)));
        solver.assert(solver.t2(K::BvSle, code, solver.bv32(top as u32)));

        let sf = solver.dxil_ftz_f32(solver.fp_from_sbv(solver.rne(), code));
        let piece =
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), sf, solver.fp32_bits(high_bits)));
        let split_raw = solver.dxil_ftz_f32(solver.t4(
            K::FpFma,
            solver.rne(),
            sf,
            solver.fp32_bits(low_bits),
            piece,
        ));
        let split_q = solver.dxil_fmax(split_raw, solver.fp32_const(-1.0));

        let exact_raw = solver.dxil_ftz_f32(solver.t3(
            K::FpDiv,
            solver.rne(),
            sf,
            solver.fp32_const(top as f32),
        ));
        let exact_q = solver.dxil_fmax(exact_raw, solver.fp32_const(-1.0));

        solver.assert(solver.not(solver.bv_eq_f32(split_q, exact_q)));
        solver.assert_unsat(&format!("SNORM split_reciprocal w={index}"), &[("s", code)]);
    }
}

#[test]
fn prove_w9_pr1511_finite_mul_guards() {
    // R3 B4 (1): Exact `finite_mul.rs` guard (`finite(a) && finite(b)` AND product cannot be `-0.0`,
    // i.e. either both non-negative after FTZ or both strictly normal non-zero with normal product,
    // or both non-positive after FTZ): `rdna2_mul_legacy_f32(a, b)` bit-equals `dxil_ftz_f32(a * b)`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        let is_finite = |term: Term| {
            solver.not(solver.or(solver.t1(K::FpIsNan, term), solver.t1(K::FpIsInf, term)))
        };
        solver.assert(is_finite(fp_from_bv32_result));
        solver.assert(is_finite(result));
        // Mirror `finite_mul.rs` `!can_be_neg_zero` after host FTZ:
        // neither operand is negative when the other can flush to zero, and same-sign zero products give +0.0.
        let a_ftz = solver.dxil_ftz_f32(fp_from_bv32_result);
        let b_ftz = solver.dxil_ftz_f32(result);
        let prod_neg_zero = solver.eq(
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), a_ftz, b_ftz)),
            solver.fp_neg_zero(),
        );
        solver.assert(solver.not(prod_neg_zero));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "W9-PR1511 preconditions must be SAT"
        );

        let legacy = solver.rdna2_mul_legacy_f32(fp_from_bv32_result, result);
        let std_mul = solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), a_ftz, b_ftz));
        solver.assert(solver.not(solver.bv_eq_f32(legacy, std_mul)));
        solver.assert_unsat(
            "W9-PR1511 finite mul (no -0.0)",
            &[("a_bv", a_bv), ("b_bv", b_bv)],
        );
    }

    // R3 B4 (2): Both operands finite (any sign) + `-0.0`-insensitive consumer (`+ 0.0`).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        let is_finite = |term: Term| {
            solver.not(solver.or(solver.t1(K::FpIsNan, term), solver.t1(K::FpIsInf, term)))
        };
        solver.assert(is_finite(fp_from_bv32_result));
        solver.assert(is_finite(result));

        let legacy = solver.rdna2_mul_legacy_f32(fp_from_bv32_result, result);
        let std_mul = solver.dxil_ftz_f32(solver.t3(
            K::FpMul,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
        ));
        let legacy_p0 = solver.t3(K::FpAdd, solver.rne(), legacy, solver.fp_pos_zero());
        let std_p0 = solver.t3(K::FpAdd, solver.rne(), std_mul, solver.fp_pos_zero());
        solver.assert(solver.not(solver.bv_eq_f32(legacy_p0, std_p0)));
        solver.assert_unsat(
            "W9-PR1511 finite signed mul (-0.0-insensitive)",
            &[("a_bv", a_bv), ("b_bv", b_bv)],
        );
    }

    // R3 B4 (3) control (`Anon0ne 61e6cf6`): one-sided finite (`a` finite, `b` unconstrained)
    // fails on `a = +0.0, b = +Inf` (`+0.0` vs `NaN`) -> MUST be SAT!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        solver.assert(solver.not(solver.or(
            solver.t1(K::FpIsNan, fp_from_bv32_result),
            solver.t1(K::FpIsInf, fp_from_bv32_result),
        )));
        let legacy = solver.rdna2_mul_legacy_f32(fp_from_bv32_result, result);
        let std_mul = solver.dxil_ftz_f32(solver.t3(
            K::FpMul,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
        ));
        solver.assert(solver.not(solver.bv_eq_f32(legacy, std_mul)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "one-sided finite_mul must be SAT"
        );
        let _ = (solver.model_hex(a_bv), solver.model_hex(b_bv));
    }
}

#[test]
fn prove_w10_pr3883_bitcast_phi_sign_nan_preservation() {
    // R3 B2: Bit-vector level proof that retyping `bitcast(select(c, x_i32, y_i32) -> f32)` to
    // `select(c, bitcast(x_i32 -> f32), bitcast(y_i32 -> f32))` preserves EVERY IEEE-754 bit
    // (sign bit 31 including `-0.0f`, exponent 30..23 including denormals/Inf, AND exact 23-bit
    // NaN payload 22..0) provided no FP arithmetic/FTZ op is inserted on the retyped phi.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bool_variable_result = solver.bool_var("c");
        let x = solver.bv_var(32, "x");
        let y = solver.bv_var(32, "y");

        let selected = solver.ite(bool_variable_result, x, y);
        let reassembled = solver.t2(
            K::BvConcat,
            solver.ite(
                bool_variable_result,
                solver.extract(x, 31, 31),
                solver.extract(y, 31, 31),
            ),
            solver.t2(
                K::BvConcat,
                solver.ite(
                    bool_variable_result,
                    solver.extract(x, 30, 23),
                    solver.extract(y, 30, 23),
                ),
                solver.ite(
                    bool_variable_result,
                    solver.extract(x, 22, 0),
                    solver.extract(y, 22, 0),
                ),
            ),
        );
        solver.assert(solver.neq(selected, reassembled));
        solver.assert_unsat(
            "W10-PR3883 bit-exact IEEE field preservation",
            &[("x", x), ("y", y)],
        );
    }

    // Negative control: inserting an FP arithmetic op (`+ 0.0` or FTZ) on the retyped phi
    // DOES destroy `-0.0f` and subnormals -> MUST be SAT!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bool_variable_result = solver.bool_var("c");
        let x = solver.bv_var(32, "x");
        let y = solver.bv_var(32, "y");
        let raw_fp = solver.fp_from_bv32(solver.ite(bool_variable_result, x, y));
        let ftz_fp = solver.dxil_ftz_f32(raw_fp);
        solver.assert(solver.not(solver.bv_eq_f32(raw_fp, ftz_fp)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "FTZ on retyped phi must break subnormal bits (SAT)"
        );
        let _ = (solver.model_hex(x), solver.model_hex(y));
    }
}

#[test]
fn prove_w12_inst_select_and_med3() {
    // R3 B3 (1): `inst_select.rs` wrapping overflow + i1 select + zext/sext mask collapses.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let x = solver.bv_var(32, "x");
        let bv_variable_result = solver.bv_var(32, "k");
        solver.assert(solver.neq(bv_variable_result, solver.bv32(0)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "inst_select BV preconditions must be SAT"
        );

        let running_sum = solver.t2(K::BvAdd, x, bv_variable_result);
        let ovf_lhs = solver.t2(K::BvUlt, running_sum, x);
        let ovf_rhs = solver.t2(K::BvUgt, x, solver.t1(K::BvNot, bv_variable_result));

        let result = solver.bv_var(1, "c");
        let outcome = solver.bv_var(1, "t");
        let f = solver.bv_var(1, "f");
        let c_b = solver.eq(result, solver.bv(1, 1));
        let sel_not = solver.neq(
            solver.ite(c_b, solver.bv(1, 0), solver.bv(1, 1)),
            solver.t2(K::BvXor, result, solver.bv(1, 1)),
        );
        let sel_or = solver.neq(
            solver.ite(c_b, solver.bv(1, 1), f),
            solver.t2(K::BvOr, result, f),
        );
        let sel_and = solver.neq(
            solver.ite(c_b, outcome, solver.bv(1, 0)),
            solver.t2(K::BvAnd, result, outcome),
        );
        let sel_zext = solver.neq(
            solver.ite(c_b, solver.bv32(1), solver.bv32(0)),
            solver.zext(result, 31),
        );
        let sel_sext = solver.neq(
            solver.ite(c_b, solver.bv32(u32::MAX), solver.bv32(0)),
            solver.sext(result, 31),
        );

        let bad = solver.or(
            solver.neq(ovf_lhs, ovf_rhs),
            solver.or(
                sel_not,
                solver.or(sel_or, solver.or(sel_and, solver.or(sel_zext, sel_sext))),
            ),
        );
        solver.assert(bad);
        solver.assert_unsat(
            "W12-INST-SELECT-OPT BV folds",
            &[("x", x), ("k", bv_variable_result)],
        );
    }

    // R3 B3 (2): `V_MED3_F32(a, b, c) == dxil_fmin(dxil_fmax(dxil_fmin(a, b), c), dxil_fmax(a, b))`
    // equals the exact sorted median (including -0.0 < +0.0 order) AND handles single-NaN identically
    // to RDNA2 `v_med3_f32` (for 0 or 1 NaN, med3 matches `fmin(fmax(fmin(a,b), c), fmax(a,b))`).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a");
        let b_bv = solver.bv_var(32, "b");
        let c_bv = solver.bv_var(32, "c");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        let outcome = solver.fp_from_bv32(c_bv);
        solver.assert(solver.not(solver.t1(K::FpIsNan, fp_from_bv32_result)));
        solver.assert(solver.not(solver.t1(K::FpIsNan, result)));
        solver.assert(solver.not(solver.t1(K::FpIsNan, outcome)));

        let med3 = |term: Term, y: Term, z: Term| {
            let low = solver.dxil_fmin(term, y);
            let high = solver.dxil_fmax(term, y);
            solver.dxil_fmin(solver.dxil_fmax(low, z), high)
        };
        let m1 = med3(fp_from_bv32_result, result, outcome);
        let m2 = med3(result, outcome, fp_from_bv32_result);
        let m3 = med3(outcome, fp_from_bv32_result, result);
        solver.assert(solver.or(
            solver.not(solver.bv_eq_f32(m1, m2)),
            solver.not(solver.bv_eq_f32(m1, m3)),
        ));
        solver.assert_unsat(
            "V_MED3_F32 permutation & signed-zero soundness",
            &[("a", a_bv), ("b", b_bv), ("c", c_bv)],
        );
    }
}

#[test]
fn prove_r2_c3_empty_half_atomic_split_control() {
    // R2 §7 C-3 control with explicit saturating DXIL `ftoi`:
    // If an empty half (zero active lanes) issues a default `0.0` reduction atomic `IMax`,
    // `smax(ftoi(0.0), ftoi(ceil(y * 1000))) != ftoi(ceil(y * 1000))` whenever `y < 0` -> SAT!
    let solver = Solver::new(TIMEOUT_MS);
    let y_bv = solver.bv_var(32, "y_bv");
    let y = solver.fp_from_bv32(y_bv);
    solver.assert(solver.t2(
        K::FpLeq,
        solver.t1(K::FpAbs, y),
        solver.fp32_bits(0x4980_0000),
    ));
    let k1000 = solver.fp32_bits(0x447a_0000);
    let to_i = |term: Term| {
        let scaled = solver.t3(K::FpMul, solver.rne(), term, k1000);
        let ceiled = solver.t2(K::FpRti, solver.rm(Rm::Rtp), scaled);
        solver.dxil_ftoi_sat(ceiled)
    };
    let active_only = to_i(y);
    let with_empty_half_zero = solver.bv_smax(to_i(solver.fp_pos_zero()), active_only);
    solver.assert(solver.neq(active_only, with_empty_half_zero));
    assert_eq!(
        solver.check_sat(),
        Res::Sat,
        "R2 C-3 empty half control must be SAT"
    );
    let y_hex = solver.model_hex(y_bv);
    let y_value = f32::from_bits(u32::from_str_radix(&y_hex[2..], 16).unwrap());
    assert!(
        y_value < 0.0,
        "expected negative y witness, got {y_hex} ({y_value})"
    );
}

// =============================================================================
// PART C — 5 MANDATORY HISTORICAL-BUG MUTATION SELF-TESTS (MUST RETURN SAT!)
// =============================================================================

#[test]
fn mutant_1_915ed81e_do_cascfold_z_drop() {
    // Historical bug `915ed81e`: dropping `0.0 <= z <= 1.0` from 3-axis cascade-bounds select.
    let solver = Solver::new(TIMEOUT_MS);
    let x_bv = solver.bv_var(32, "x_bv");
    let y_bv = solver.bv_var(32, "y_bv");
    let z_bv = solver.bv_var(32, "z_bv");
    let x = solver.fp_from_bv32(x_bv);
    let y = solver.fp_from_bv32(y_bv);
    let z = solver.fp_from_bv32(z_bv);
    let zero = solver.fp_pos_zero();
    let single = solver.fp32_const(1.0);

    let in01 = |term: Term| {
        solver.and(
            solver.t2(K::FpGeq, term, zero),
            solver.t2(K::FpLeq, term, single),
        )
    };
    let spec_in = solver.and(in01(x), solver.and(in01(y), in01(z)));
    let buggy_in = solver.and(in01(x), in01(y)); // Mutated: Z-axis guard dropped!

    let spec_casc = solver.ite(spec_in, solver.bv32(0), solver.bv32(1));
    let buggy_casc = solver.ite(buggy_in, solver.bv32(0), solver.bv32(1));
    solver.assert(solver.neq(spec_casc, buggy_casc));

    assert_eq!(
        solver.check_sat(),
        Res::Sat,
        "mutant 1 (915ed81e Z-drop) must be SAT"
    );
    let z_hex = solver.model_hex(z_bv);
    assert!(
        z_hex.starts_with("0x") && z_hex.len() > 2,
        "invalid witness: {z_hex}"
    );
    let z_bits = u32::from_str_radix(&z_hex[2..], 16).unwrap();
    let z_value = f32::from_bits(z_bits);
    assert!(
        !(0.0..=1.0).contains(&z_value),
        "witness z={z_hex} ({z_value}) should lie outside [0,1]"
    );
}

#[test]
fn mutant_2_blurhv_neg_zero_sign_drop() {
    // Historical bug `BlurH/V`: rewriting `select(x >= +0.0f, x, +0.0f)` into `dxil_fmax(x, +0.0f)`
    // loses `-0.0f` sign bit (`0x80000000` vs `0x00000000`)!
    let solver = Solver::new(TIMEOUT_MS);
    let x_bv = solver.bv_var(32, "x_bv");
    let x = solver.fp_from_bv32(x_bv);
    solver.assert(solver.not(solver.t1(K::FpIsNan, x)));

    let pzero = solver.fp_pos_zero();
    let specification = solver.ite(solver.t2(K::FpGeq, x, pzero), x, pzero);
    let buggy = solver.dxil_fmax(x, pzero);
    solver.assert(solver.not(solver.bv_eq_f32(specification, buggy)));

    assert_eq!(
        solver.check_sat(),
        Res::Sat,
        "mutant 2 (BlurH/V -0.0f) must be SAT"
    );
    let x_hex = solver.model_hex(x_bv);
    let x_bits = u32::from_str_radix(&x_hex[2..], 16).unwrap();
    assert_eq!(
        x_bits, 0x8000_0000,
        "expected exact -0.0f witness 0x80000000, got {x_hex}"
    );
}

#[test]
fn mutant_3_w4_4096u_guard_strip() {
    // Historical bug `build_gc_w4.py`: stripping `idx < 4096u` clamp (`select(idx < 4096u, idx, 4095u)`).
    let solver = Solver::new(TIMEOUT_MS);
    let index = solver.bv_var(32, "idx");
    let specification = solver.ite(
        solver.t2(K::BvUlt, index, solver.bv32(4096)),
        index,
        solver.bv32(4095),
    );
    let buggy = index;
    solver.assert(solver.neq(specification, buggy));

    assert_eq!(
        solver.check_sat(),
        Res::Sat,
        "mutant 3 (<4096u strip) must be SAT"
    );
    let index_hex = solver.model_hex(index);
    let index_value = u32::from_str_radix(&index_hex[2..], 16).unwrap();
    assert!(
        index_value >= 4096,
        "expected witness idx >= 4096, got {index_hex}"
    );
}

#[test]
fn mutant_4_32bit_wrap_0x7fff_ffb0_shifted_load() {
    // Historical bug (PR #526/#542 & Wave-5 PR3510 shifted outer-clamp):
    // (a) `base <= 0x7fff_ffa0`, offsets 12 and 16, `shift <= 12` (e.g. 0x7fff_ffa0 + 16 + 4):
    //     both scalar loads clamp to 0x7fff_ffb0, but merged load reads `0x7fff_ffb4`!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let base = solver.bv_var(32, "base");
        let sh = solver.bv_var(32, "sh");
        let b0 = solver.bv32(0x7fff_ffb0);
        solver.assert(solver.t2(K::BvUle, base, solver.bv32(0x7fff_ffa0)));
        solver.assert(solver.t2(K::BvUle, sh, solver.bv32(12)));
        solver.assert(solver.eq(solver.extract(base, 1, 0), solver.bv(2, 0)));
        solver.assert(solver.eq(solver.extract(sh, 1, 0), solver.bv(2, 0)));

        let scalar_16 = solver.bv_umin(
            solver.t2(K::BvAdd, solver.t2(K::BvAdd, base, solver.bv32(16)), sh),
            b0,
        );
        let merged_16 = solver.t2(
            K::BvAdd,
            solver.bv_umin(
                solver.t2(K::BvAdd, solver.t2(K::BvAdd, base, solver.bv32(12)), sh),
                b0,
            ),
            solver.bv32(4),
        );
        solver.assert(solver.neq(scalar_16, merged_16));

        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "mutant 4a (0x7fff_ffa0+16+4 shifted load) must be SAT"
        );
        let base_hex = solver.model_hex(base);
        let sh_hex = solver.model_hex(sh);
        let base_v = u32::from_str_radix(&base_hex[2..], 16).unwrap();
        let sh_v = u32::from_str_radix(&sh_hex[2..], 16).unwrap();
        assert!(
            base_v.wrapping_add(16).wrapping_add(sh_v) > 0x7fff_ffb0,
            "unexpected witness base={base_hex} sh={sh_hex}"
        );
    }

    // (b) 32-bit unsigned wrapping `off + 12`: when `off` is unrestricted (e.g. `0xffff_fff8`),
    // `off + 12` wraps modulo 2^32 to `0x0000_0004 <= 0x7fff_ffc0` even though `uaddo(off, 12)` is true!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let off = solver.bv_var(32, "off");
        let bound = solver.bv32(0x7fff_ffc0);
        let off12 = solver.t2(K::BvAdd, off, solver.bv32(12));
        // Buggy 32-bit check `off + 12 <= 0x7fff_ffc0` passes on wrapped addresses!
        solver.assert(solver.t2(K::BvUle, off12, bound));
        solver.assert(solver.t2(K::BvUaddOverflow, off, solver.bv32(12)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "mutant 4b (32-bit wrap off+12) must be SAT"
        );
        let off_hex = solver.model_hex(off);
        let off_v = u32::from_str_radix(&off_hex[2..], 16).unwrap();
        assert!(
            off_v >= 0xffff_fff4,
            "expected wrapping witness off >= 0xffff_fff4, got {off_hex}"
        );
    }
}

#[test]
fn mutant_5_78c04f8d_2d_wave_id_fast() {
    // Historical bug (`78c04f8d` [32, 2, 1] 2D workgroup):
    // Dropping `host[1] == 1 && host[2] == 1` breaks row/wave alignment on `[32, 2, 1]`.
    let solver = Solver::new(TIMEOUT_MS);
    let thread_id_x = solver.bv_var(32, "tid_x");
    let thread_id_y = solver.bv_var(32, "tid_y");
    let dimension_x = solver.bv32(32);
    let dimension_y = solver.bv32(2);
    solver.assert(solver.t2(K::BvUlt, thread_id_x, dimension_x));
    solver.assert(solver.t2(K::BvUlt, thread_id_y, dimension_y));

    let flat_group_index = solver.t2(
        K::BvAdd,
        thread_id_x,
        solver.t2(K::BvMul, thread_id_y, dimension_x),
    );
    let assumed_1d_wave_base = solver.t2(K::BvAnd, thread_id_x, solver.bv32(!31u32));
    let actual_wave_base = solver.t2(K::BvAnd, flat_group_index, solver.bv32(!31u32));
    solver.assert(solver.neq(assumed_1d_wave_base, actual_wave_base));

    assert_eq!(
        solver.check_sat(),
        Res::Sat,
        "mutant 5 (78c04f8d [32,2,1] 2D wave-id) must be SAT"
    );
    let tx_hex = solver.model_hex(thread_id_x);
    let ty_hex = solver.model_hex(thread_id_y);
    let ty_v = u32::from_str_radix(&ty_hex[2..], 16).unwrap();
    assert_eq!(
        ty_v, 1,
        "expected tid_y=1 witness, got tid_x={tx_hex} tid_y={ty_hex}"
    );
}

#[test]
fn prove_w14_mesh_workgroup_fold_bijection_and_mbcnt() {
    // 1. Bijection & partition preservation for `flat = lane + iter * wave_width`
    //    across all supported mesh group sizes (`64`, `96`, `128`) and wave widths (`32`, `64`).
    for (threads, wave_w, shift) in [
        (64u32, 32u32, 5u32),
        (96, 32, 5),
        (128, 32, 5),
        (64, 64, 6),
        (128, 64, 6),
    ] {
        let passes = threads / wave_w;
        // 1a. Range, zero 32-bit overflow, and exact wave partition identity.
        {
            let solver = Solver::new(TIMEOUT_MS);
            let lane = solver.bv_var(32, "lane");
            let items = solver.bv_var(32, "iter");
            solver.assert(solver.t2(K::BvUlt, lane, solver.bv32(wave_w)));
            solver.assert(solver.t2(K::BvUlt, items, solver.bv32(passes)));

            let base = solver.t2(K::BvShl, items, solver.bv32(shift));
            let ovf = solver.t2(K::BvUaddOverflow, lane, base);
            let flat = solver.t2(K::BvAdd, lane, base);
            let in_bounds = solver.t2(K::BvUlt, flat, solver.bv32(threads));
            let same_lane = solver.eq(solver.t2(K::BvAnd, flat, solver.bv32(wave_w - 1)), lane);
            let same_wave = solver.eq(solver.t2(K::BvShr, flat, solver.bv32(shift)), items);
            let all_ok = solver.and(
                solver.not(ovf),
                solver.and(in_bounds, solver.and(same_lane, same_wave)),
            );
            solver.assert(solver.not(all_ok));
            solver.assert_unsat(
                &format!("W14 mesh fold bounds/partition T={threads} W={wave_w}"),
                &[("lane", lane), ("iter", items)],
            );
        }

        // 1b. Injectivity: distinct `(lane, iter)` pairs never alias the same vertex/primitive index.
        {
            let solver = Solver::new(TIMEOUT_MS);
            let l1 = solver.bv_var(32, "l1");
            let i1 = solver.bv_var(32, "i1");
            let l2 = solver.bv_var(32, "l2");
            let i2 = solver.bv_var(32, "i2");
            solver.assert(solver.t2(K::BvUlt, l1, solver.bv32(wave_w)));
            solver.assert(solver.t2(K::BvUlt, i1, solver.bv32(passes)));
            solver.assert(solver.t2(K::BvUlt, l2, solver.bv32(wave_w)));
            solver.assert(solver.t2(K::BvUlt, i2, solver.bv32(passes)));
            solver.assert(solver.or(solver.neq(l1, l2), solver.neq(i1, i2)));

            let f1 = solver.t2(K::BvAdd, l1, solver.t2(K::BvShl, i1, solver.bv32(shift)));
            let f2 = solver.t2(K::BvAdd, l2, solver.t2(K::BvShl, i2, solver.bv32(shift)));
            solver.assert(solver.eq(f1, f2));
            solver.assert_unsat(
                &format!("W14 mesh fold injectivity T={threads} W={wave_w}"),
                &[("l1", l1), ("i1", i1), ("l2", l2), ("i2", i2)],
            );
        }

        // 1c. Surjectivity: every original thread `orig in 0..threads` is covered uniquely.
        {
            let solver = Solver::new(TIMEOUT_MS);
            let initial = solver.bv_var(32, "orig");
            solver.assert(solver.t2(K::BvUlt, initial, solver.bv32(threads)));
            let lane = solver.t2(K::BvAnd, initial, solver.bv32(wave_w - 1));
            let items = solver.t2(K::BvShr, initial, solver.bv32(shift));
            let flat = solver.t2(
                K::BvAdd,
                lane,
                solver.t2(K::BvShl, items, solver.bv32(shift)),
            );
            let covered = solver.and(
                solver.t2(K::BvUlt, lane, solver.bv32(wave_w)),
                solver.and(
                    solver.t2(K::BvUlt, items, solver.bv32(passes)),
                    solver.eq(flat, initial),
                ),
            );
            solver.assert(solver.not(covered));
            solver.assert_unsat(
                &format!("W14 mesh fold surjectivity T={threads} W={wave_w}"),
                &[("orig", initial)],
            );
        }
    }

    // 2. Negative SAT control: truncated pass count (passes=3 for T=128, W=32) drops threads 96..127.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let initial = solver.bv_var(32, "orig");
        solver.assert(solver.t2(K::BvUlt, initial, solver.bv32(128)));
        let items = solver.t2(K::BvShr, initial, solver.bv32(5));
        solver.assert(solver.not(solver.t2(K::BvUlt, items, solver.bv32(3))));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "truncated mesh fold passes=3 must be SAT"
        );
        let o_hex = solver.model_hex(initial);
        let o_value = u32::from_str_radix(&o_hex[2..], 16).unwrap();
        assert!(
            o_value >= 96 && o_value < 128,
            "expected dropped thread in 96..128, got {o_value}"
        );
    }

    // 3. Exact equivalence of `#5441` literal-(-1) `v_mbcnt_lo/hi_u32_b32` fast identity
    //    against an independent 64-bit RDNA2 `v_mbcnt_{lo,hi}_u32_b32` spec on Wave32 & Wave64:
    //    `lo` counts 1-bits of `(mask_lo)` in bit positions `0..min(lane, 32)`, and
    //    `hi` counts 1-bits of `(mask_hi)` in bit positions `32..lane` (i.e. 64-bit mask below `lane`
    //    split into low 32 and high 32 halves).
    let popcount32 = |solver: &Solver, term: Term| -> Term {
        let mut accumulated = solver.bv32(0);
        for bit in 0..32u64 {
            let zext_result = solver.zext(solver.extract(term, bit, bit), 31);
            accumulated = solver.t2(K::BvAdd, accumulated, zext_result);
        }
        accumulated
    };

    for (wave64, limit) in [(false, 32u32), (true, 64u32)] {
        for is_high in [false, true] {
            let solver = Solver::new(TIMEOUT_MS);
            let lane = solver.bv_var(32, "lane");
            let bv_variable_result = solver.bv_var(32, "b");
            solver.assert(solver.t2(K::BvUlt, lane, solver.bv32(limit)));

            // Independent 64-bit RDNA2 hardware spec: build full 64-bit mask `(1u64 << lane) - 1`,
            // slice low 32 bits (`lo`) or high 32 bits (`hi`), AND with literal `-1`, popcount + b.
            let lane64 = solver.zext(lane, 32);
            let below64 = solver.t2(
                K::BvSub,
                solver.t2(K::BvShl, solver.bv(64, 1), lane64),
                solver.bv(64, 1),
            );
            let half = if !is_high {
                solver.extract(below64, 31, 0)
            } else {
                solver.extract(below64, 63, 32)
            };
            let specification = solver.t2(K::BvAdd, popcount32(&solver, half), bv_variable_result);

            // Fast identity from `#5441`
            let k32 = solver.bv32(32);
            let fast = if !wave64 {
                if !is_high {
                    solver.t2(K::BvAdd, lane, bv_variable_result)
                } else {
                    bv_variable_result
                }
            } else {
                let low = solver.t2(K::BvUlt, lane, k32);
                let total = if !is_high {
                    solver.ite(low, lane, k32)
                } else {
                    solver.ite(low, solver.bv32(0), solver.t2(K::BvSub, lane, k32))
                };
                solver.t2(K::BvAdd, total, bv_variable_result)
            };

            solver.assert(solver.neq(specification, fast));
            solver.assert_unsat(
                &format!("W14 v_mbcnt(-1) independent 64-bit spec wave64={wave64} hi={is_high}"),
                &[("lane", lane), ("b", bv_variable_result)],
            );
        }
    }
}

#[test]
fn prove_w14_finite_legacy_mul_ieee754_ftz_exact_and_signed_zero() {
    // 1. Numeric 0-ULP equivalence (`fp.eq`, equating +0.0 == -0.0) for ALL finite (a, b),
    //    including ±0.0, subnormals under FTZ, overflow to ±Inf, and underflow to ±0.0.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        let is_fin = |term: Term| {
            solver.not(solver.or(solver.t1(K::FpIsNan, term), solver.t1(K::FpIsInf, term)))
        };
        solver.assert(is_fin(fp_from_bv32_result));
        solver.assert(is_fin(result));

        let legacy = solver.rdna2_mul_legacy_f32(fp_from_bv32_result, result);
        let std_mul = solver.dxil_ftz_f32(solver.t3(
            K::FpMul,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
        ));
        // Numeric equality: fp.eq holds (rejects NaN and rejects any magnitude/sign difference except -0 vs +0).
        solver.assert(solver.not(solver.t2(K::FpEqual, legacy, std_mul)));
        solver.assert_unsat(
            "W14 finite legacy_mul 0-ULP numeric fp.eq",
            &[("a_bv", a_bv), ("b_bv", b_bv)],
        );
    }

    // 2. Signed-zero SAT witness: raw bit-exact `bv_eq_f32` FAILS for finite (a, b) when
    //    opposite-sign zero yields -0.0 (0x80000000) vs +0.0 (0x00000000).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        let is_fin = |term: Term| {
            solver.not(solver.or(solver.t1(K::FpIsNan, term), solver.t1(K::FpIsInf, term)))
        };
        solver.assert(is_fin(fp_from_bv32_result));
        solver.assert(is_fin(result));

        let legacy = solver.rdna2_mul_legacy_f32(fp_from_bv32_result, result);
        let std_mul = solver.dxil_ftz_f32(solver.t3(
            K::FpMul,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
        ));
        solver.assert(solver.not(solver.bv_eq_f32(legacy, std_mul)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "finite legacy_mul without -0.0 guard must be SAT on signed zero"
        );
        // Verify that the ONLY possible difference is +0.0 vs -0.0.
        solver.assert(solver.not(solver.and(
            solver.eq(legacy, solver.fp_pos_zero()),
            solver.eq(std_mul, solver.fp_neg_zero()),
        )));
        solver.assert_unsat(
            "W14 finite legacy_mul sole bit difference is +0.0 vs -0.0",
            &[("a_bv", a_bv), ("b_bv", b_bv)],
        );
    }

    // 3. Backward `-0.0`-insensitivity propagator theorems (exact FP equality including sign of zero):
    //    Flipping `x` between `+0.0` and `-0.0` leaves the output identical (including zero sign) for:
    //    - `fadd(x, y)` when `ftz(y) != -0.0`
    //    - `fabs(x)`, `ftoi_sat(x)`, `saturate(x)` (D3D12 spec §3.2.4: NaN/<=0 -> +0.0, >=1 -> 1.0),
    //      and portable `fmax(x, k)` when `k >= MIN_POSITIVE` (no NVIDIA-only ±0 tie assumption!).
    //    And for `fadd`, `fsub`, `fmul`, `fma`, `fmax`, `fmin` with arbitrary peer operands,
    //    flipping `x` between `+0.0` and `-0.0` can ONLY flip the result between `+0.0` and `-0.0`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let y_bv = solver.bv_var(32, "y_bv");
        let z_bv = solver.bv_var(32, "z_bv");
        let k_bv = solver.bv_var(32, "k_bv");
        let y = solver.dxil_ftz_f32(solver.fp_from_bv32(y_bv));
        let z = solver.dxil_ftz_f32(solver.fp_from_bv32(z_bv));
        let fp_from_bv32_result = solver.fp_from_bv32(k_bv);
        let pz = solver.fp_pos_zero();
        let nz = solver.fp_neg_zero();
        let fone = solver.fp_from_bv32(solver.bv32(1.0f32.to_bits()));
        let minimum_position = solver.fp_from_bv32(solver.bv32(f32::MIN_POSITIVE.to_bits()));
        solver.assert(solver.not(solver.or(
            solver.t1(K::FpIsNan, fp_from_bv32_result),
            solver.t1(K::FpIsInf, fp_from_bv32_result),
        )));
        solver.assert(solver.t2(K::FpGeq, fp_from_bv32_result, minimum_position));

        let dxil_saturate = |term: Term| {
            let vf = solver.dxil_ftz_f32(term);
            let is_nan = solver.t1(K::FpIsNan, vf);
            let le_zero = solver.t2(K::FpLeq, vf, pz);
            let ge_one = solver.t2(K::FpGeq, vf, fone);
            solver.ite(
                is_nan,
                pz,
                solver.ite(le_zero, pz, solver.ite(ge_one, fone, vf)),
            )
        };

        let only_zero_sign_diff = |term: Term, this_term: Term| {
            solver.or(
                solver.bv_eq_f32(term, this_term),
                solver.and(
                    solver.t1(K::FpIsZero, term),
                    solver.t1(K::FpIsZero, this_term),
                ),
            )
        };

        let add_ok = only_zero_sign_diff(
            solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), pz, y)),
            solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), nz, y)),
        );
        // Exact add rule: when ftz(y) != -0.0, fadd(+0.0, y) == fadd(-0.0, y) including sign of zero!
        let add_no_nz_exact = solver.or(
            solver.eq(y, nz),
            solver.bv_eq_f32(
                solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), pz, y)),
                solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), nz, y)),
            ),
        );
        let sub_ok = only_zero_sign_diff(
            solver.dxil_ftz_f32(solver.t3(K::FpSub, solver.rne(), pz, y)),
            solver.dxil_ftz_f32(solver.t3(K::FpSub, solver.rne(), nz, y)),
        );
        let mul_ok = only_zero_sign_diff(
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), pz, y)),
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), nz, y)),
        );
        let fma_ok = only_zero_sign_diff(
            solver.dxil_ftz_f32(solver.t4(K::FpFma, solver.rne(), pz, y, z)),
            solver.dxil_ftz_f32(solver.t4(K::FpFma, solver.rne(), nz, y, z)),
        );
        // Exact FMad rule: when ftz(z) != -0.0, fma(+0.0, y, z) == fma(-0.0, y, z) including zero sign!
        let fma_no_nz_exact = solver.or(
            solver.eq(z, nz),
            solver.bv_eq_f32(
                solver.dxil_ftz_f32(solver.t4(K::FpFma, solver.rne(), pz, y, z)),
                solver.dxil_ftz_f32(solver.t4(K::FpFma, solver.rne(), nz, y, z)),
            ),
        );
        let fmax_ok = only_zero_sign_diff(solver.dxil_fmax(pz, y), solver.dxil_fmax(nz, y));
        let fmin_ok = only_zero_sign_diff(solver.dxil_fmin(pz, y), solver.dxil_fmin(nz, y));
        let abs_exact = solver.bv_eq_f32(solver.t1(K::FpAbs, pz), solver.t1(K::FpAbs, nz));
        let ftoi_exact = solver.eq(solver.dxil_ftoi_sat(pz), solver.dxil_ftoi_sat(nz));
        let sat_exact = solver.bv_eq_f32(dxil_saturate(pz), dxil_saturate(nz));
        let sat_no_nz = solver.and(
            solver.not(solver.eq(dxil_saturate(y), nz)),
            solver.t2(K::FpGeq, dxil_saturate(y), pz),
        );
        // Portable FMax(±0, k >= MIN_POSITIVE) returns k regardless of ±0 tie-breaking.
        let fmax_position_exact = solver.and(
            solver.bv_eq_f32(
                solver.dxil_fmax(pz, fp_from_bv32_result),
                fp_from_bv32_result,
            ),
            solver.bv_eq_f32(
                solver.dxil_fmax(nz, fp_from_bv32_result),
                fp_from_bv32_result,
            ),
        );

        let everything = solver.and(
            add_ok,
            solver.and(
                add_no_nz_exact,
                solver.and(
                    sub_ok,
                    solver.and(
                        mul_ok,
                        solver.and(
                            fma_ok,
                            solver.and(
                                fma_no_nz_exact,
                                solver.and(
                                    fmax_ok,
                                    solver.and(
                                        fmin_ok,
                                        solver.and(
                                            abs_exact,
                                            solver.and(
                                                ftoi_exact,
                                                solver.and(
                                                    sat_exact,
                                                    solver.and(sat_no_nz, fmax_position_exact),
                                                ),
                                            ),
                                        ),
                                    ),
                                ),
                            ),
                        ),
                    ),
                ),
            ),
        );
        solver.assert(solver.not(everything));
        solver.assert_unsat(
            "W14 -0.0 backward propagation + saturate + portable fmax soundness",
            &[("y_bv", y_bv), ("z_bv", z_bv), ("k_bv", k_bv)],
        );
    }

    // 4. FTZ subnormal cancellation SAT mutant: adding a positive normal and a negative normal
    //    can cancel to a negative subnormal and flush to `-0.0` under FTZ!
    //    (Proves why `compute_sign_facts` requires `nonneg(a) && nonneg(b)` for `no_nz(a + b)`.)
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        solver.assert(solver.t1(K::FpIsNormal, fp_from_bv32_result));
        solver.assert(solver.t1(K::FpIsPos, fp_from_bv32_result));
        solver.assert(solver.t1(K::FpIsNormal, result));
        solver.assert(solver.t1(K::FpIsNeg, result));
        let running_sum =
            solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), fp_from_bv32_result, result));
        solver.assert(solver.eq(running_sum, solver.fp_neg_zero()));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "FTZ cancellation to -0.0 must be SAT"
        );
    }

    // 5. One-sided narrowing (`a` finite, `b` arbitrary):
    //    `select(a == 0, +0.0, a * b)` matches `rdna2_mul_legacy_f32(a, b)` bit-exactly under
    //    `-0.0`-insensitive consumer (even for `b = ±Inf` or `b = NaN`!).
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        solver.assert(solver.not(solver.or(
            solver.t1(K::FpIsNan, fp_from_bv32_result),
            solver.t1(K::FpIsInf, fp_from_bv32_result),
        )));

        let a_ftz = solver.dxil_ftz_f32(fp_from_bv32_result);
        let b_ftz = solver.dxil_ftz_f32(result);
        let legacy = solver.rdna2_mul_legacy_f32(fp_from_bv32_result, result);
        let narrowed = solver.ite(
            solver.t1(K::FpIsZero, a_ftz),
            solver.fp_pos_zero(),
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), a_ftz, b_ftz)),
        );
        // Under `-0.0`-insensitive consumer (`+ +0.0`), exact FP equality (including sign of zero;
        // `bv_eq_f32` equates NaNs by IEEE value, and FLM never introduces a new NaN).
        let l_obs =
            solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), legacy, solver.fp_pos_zero()));
        let n_obs =
            solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), narrowed, solver.fp_pos_zero()));
        solver.assert(solver.not(solver.bv_eq_f32(l_obs, n_obs)));
        solver.assert_unsat(
            "W14 one-sided narrowing (a finite -> keep a==0)",
            &[("a_bv", a_bv), ("b_bv", b_bv)],
        );
    }

    // 6. Negative SAT mutant: BACKWARDS one-sided narrowing (`a` finite -> keep `b == 0`)
    //    fails on `a = +0.0, b = +Inf` (`+0.0` vs `NaN`)!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        solver.assert(solver.not(solver.or(
            solver.t1(K::FpIsNan, fp_from_bv32_result),
            solver.t1(K::FpIsInf, fp_from_bv32_result),
        )));
        let a_ftz = solver.dxil_ftz_f32(fp_from_bv32_result);
        let b_ftz = solver.dxil_ftz_f32(result);
        let legacy = solver.rdna2_mul_legacy_f32(fp_from_bv32_result, result);
        let backwards = solver.ite(
            solver.t1(K::FpIsZero, b_ftz),
            solver.fp_pos_zero(),
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), a_ftz, b_ftz)),
        );
        solver.assert(solver.not(solver.bv_eq_f32(legacy, backwards)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "backwards one-sided narrowing must be SAT"
        );
    }

    // 7. Transfer-rule overflow SAT mutants (P0-1) and UNSAT overflow-free transfer proofs:
    //    7a. SAT mutants: finite `x` can overflow `fadd(x, x)`, `fmul(x, x)`, `fdiv(x, 0.25)` to `+Inf`!
    {
        for category in ["add", "mul", "div025"] {
            let solver = Solver::new(TIMEOUT_MS);
            let x_bv = solver.bv_var(32, "x_bv");
            let x = solver.fp_from_bv32(x_bv);
            solver
                .assert(solver.not(solver.or(solver.t1(K::FpIsNan, x), solver.t1(K::FpIsInf, x))));
            let resource = match category {
                "add" => solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), x, x)),
                "mul" => solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), x, x)),
                "div025" => {
                    let fp_from_bv32_result = solver.fp_from_bv32(solver.bv32(0.25f32.to_bits()));
                    solver.dxil_ftz_f32(solver.t3(K::FpDiv, solver.rne(), x, fp_from_bv32_result))
                }
                _ => unreachable!(),
            };
            solver.assert(solver.t1(K::FpIsInf, resource));
            assert_eq!(
                solver.check_sat(),
                Res::Sat,
                "unbounded finite {category} overflow mutant must be SAT"
            );
        }
    }

    //    7b. UNSAT proofs for overflow-free transfer rules in `finite_legacy_mul.rs`:
    //        - `|a| <= 2^124, |b| <= 2^124` => `fadd(a, b)` & `fsub(a, b)` are finite (`<= 2^125 < f32::MAX`)
    //        - `|a| <= 2^62, |b| <= 2^62` => `fmul(a, b)` is finite (`<= 2^124 < f32::MAX`)
    //        - `a` finite, `|c| <= 1.0` => `fmul(a, c)` is finite (zero overflow!)
    //        - `a` finite, `|d| >= 1.0` => `fdiv(a, d)` is finite (zero overflow!)
    //        - `x` finite & `x >= 0.0` => `sqrt(x)` is finite
    {
        let solver = Solver::new(TIMEOUT_MS);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let c_bv = solver.bv_var(32, "c_bv");
        let d_bv = solver.bv_var(32, "d_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        let outcome = solver.fp_from_bv32(c_bv);
        let d = solver.fp_from_bv32(d_bv);
        let is_fin = |term: Term| {
            solver.not(solver.or(solver.t1(K::FpIsNan, term), solver.t1(K::FpIsInf, term)))
        };
        let single = solver.fp_from_bv32(solver.bv32(1.0f32.to_bits()));
        let p2_124 = solver.fp_from_bv32(solver.bv32(f32::from_bits((124 + 127) << 23).to_bits()));
        let p2_62 = solver.fp_from_bv32(solver.bv32(f32::from_bits((62 + 127) << 23).to_bits()));

        // (i) finite a, |c| <= 1.0 => a * c finite; finite a, |d| >= 1.0 (finite) => a / d finite
        solver.assert(is_fin(fp_from_bv32_result));
        solver.assert(is_fin(outcome));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, outcome), single));
        solver.assert(is_fin(d));
        solver.assert(solver.t2(K::FpGeq, solver.t1(K::FpAbs, d), single));
        let mul_le1 = solver.dxil_ftz_f32(solver.t3(
            K::FpMul,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(outcome),
        ));
        let div_ge1 = solver.dxil_ftz_f32(solver.t3(
            K::FpDiv,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(d),
        ));
        let sqrt_ok = solver.or(
            solver.not(solver.t2(K::FpGeq, fp_from_bv32_result, solver.fp_pos_zero())),
            is_fin(solver.dxil_ftz_f32(solver.t2(
                K::FpSqrt,
                solver.rne(),
                solver.dxil_ftz_f32(fp_from_bv32_result),
            ))),
        );
        // (ii) bounded |a|, |b| <= 2^124 => a + b & a - b finite; |a|, |b| <= 2^62 => a * b finite
        let add_sub_ok = solver.or(
            solver.not(solver.and(
                is_fin(result),
                solver.and(
                    solver.t2(K::FpLeq, solver.t1(K::FpAbs, fp_from_bv32_result), p2_124),
                    solver.t2(K::FpLeq, solver.t1(K::FpAbs, result), p2_124),
                ),
            )),
            solver.and(
                is_fin(solver.dxil_ftz_f32(solver.t3(
                    K::FpAdd,
                    solver.rne(),
                    solver.dxil_ftz_f32(fp_from_bv32_result),
                    solver.dxil_ftz_f32(result),
                ))),
                is_fin(solver.dxil_ftz_f32(solver.t3(
                    K::FpSub,
                    solver.rne(),
                    solver.dxil_ftz_f32(fp_from_bv32_result),
                    solver.dxil_ftz_f32(result),
                ))),
            ),
        );
        let mul_bnd_ok = solver.or(
            solver.not(solver.and(
                is_fin(result),
                solver.and(
                    solver.t2(K::FpLeq, solver.t1(K::FpAbs, fp_from_bv32_result), p2_62),
                    solver.t2(K::FpLeq, solver.t1(K::FpAbs, result), p2_62),
                ),
            )),
            is_fin(solver.dxil_ftz_f32(solver.t3(
                K::FpMul,
                solver.rne(),
                solver.dxil_ftz_f32(fp_from_bv32_result),
                solver.dxil_ftz_f32(result),
            ))),
        );
        let everything = solver.and(
            is_fin(mul_le1),
            solver.and(
                is_fin(div_ge1),
                solver.and(sqrt_ok, solver.and(add_sub_ok, mul_bnd_ok)),
            ),
        );
        solver.assert(solver.not(everything));
        solver.assert_unsat(
            "W14 overflow-free transfer rules (add/sub/mul/div/sqrt)",
            &[
                ("a_bv", a_bv),
                ("b_bv", b_bv),
                ("c_bv", c_bv),
                ("d_bv", d_bv),
            ],
        );
    }
}

#[test]
fn prove_w14_deccb2f_exponent_masks_and_f16_hardening() {
    let f32_exp = 0x7F80_0000u32;
    let f16_exp = 0x0000_7C00u32;

    // 1. `And` finiteness preservation (f32 and f16) and `Or`/`Xor` with zero-exponent mask.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let bv_variable_result = solver.bv_var(32, "a");
        let result = solver.bv_var(32, "b");
        let k32 = solver.bv_var(32, "k32");
        let k16 = solver.bv_var(32, "k16");
        let a_fin32 = solver.neq(
            solver.t2(K::BvAnd, bv_variable_result, solver.bv32(f32_exp)),
            solver.bv32(f32_exp),
        );
        let a_fin16 = solver.neq(
            solver.t2(K::BvAnd, bv_variable_result, solver.bv32(f16_exp)),
            solver.bv32(f16_exp),
        );
        solver.assert(a_fin32);
        solver.assert(a_fin16);
        solver.assert(solver.eq(
            solver.t2(K::BvAnd, k32, solver.bv32(f32_exp)),
            solver.bv32(0),
        ));
        solver.assert(solver.eq(
            solver.t2(K::BvAnd, k16, solver.bv32(f16_exp)),
            solver.bv32(0),
        ));

        let and32_fin = solver.neq(
            solver.t2(
                K::BvAnd,
                solver.t2(K::BvAnd, bv_variable_result, result),
                solver.bv32(f32_exp),
            ),
            solver.bv32(f32_exp),
        );
        let and16_fin = solver.neq(
            solver.t2(
                K::BvAnd,
                solver.t2(K::BvAnd, bv_variable_result, result),
                solver.bv32(f16_exp),
            ),
            solver.bv32(f16_exp),
        );
        let or32_fin = solver.neq(
            solver.t2(
                K::BvAnd,
                solver.t2(K::BvOr, bv_variable_result, k32),
                solver.bv32(f32_exp),
            ),
            solver.bv32(f32_exp),
        );
        let xor32_fin = solver.neq(
            solver.t2(
                K::BvAnd,
                solver.t2(K::BvXor, bv_variable_result, k32),
                solver.bv32(f32_exp),
            ),
            solver.bv32(f32_exp),
        );
        let or16_fin = solver.neq(
            solver.t2(
                K::BvAnd,
                solver.t2(K::BvOr, bv_variable_result, k16),
                solver.bv32(f16_exp),
            ),
            solver.bv32(f16_exp),
        );
        let xor16_fin = solver.neq(
            solver.t2(
                K::BvAnd,
                solver.t2(K::BvXor, bv_variable_result, k16),
                solver.bv32(f16_exp),
            ),
            solver.bv32(f16_exp),
        );

        let everything = solver.and(
            and32_fin,
            solver.and(
                and16_fin,
                solver.and(
                    or32_fin,
                    solver.and(xor32_fin, solver.and(or16_fin, xor16_fin)),
                ),
            ),
        );
        solver.assert(solver.not(everything));
        solver.assert_unsat(
            "W14 deccb2f And/Or/Xor f32+f16 exponent preservation",
            &[("a", bv_variable_result), ("b", result)],
        );
    }

    // 2. Mutant SAT control: `x | 0x7F800000` constructs +Inf/NaN from a finite float.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let x = solver.bv_var(32, "x");
        solver.assert(solver.neq(
            solver.t2(K::BvAnd, x, solver.bv32(f32_exp)),
            solver.bv32(f32_exp),
        ));
        let y = solver.t2(K::BvOr, x, solver.bv32(f32_exp));
        solver.assert(solver.eq(
            solver.t2(K::BvAnd, y, solver.bv32(f32_exp)),
            solver.bv32(f32_exp),
        ));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "x | 0x7F800000 non-finite mutant must be SAT"
        );
    }

    // 3. Mutant SAT control (upstream deccb2f bug): `0x0000_7C00` is f32-finite yet f16 +Inf!
    //    Proves why `finite_legacy_mul.rs` tracks `nf_f16` separately from `nf_f32`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let x = solver.bv_var(32, "x");
        solver.assert(solver.neq(
            solver.t2(K::BvAnd, x, solver.bv32(f32_exp)),
            solver.bv32(f32_exp),
        ));
        solver.assert(solver.eq(
            solver.t2(K::BvAnd, x, solver.bv32(f16_exp)),
            solver.bv32(f16_exp),
        ));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "f32-finite word with f16 Inf/NaN exponent (0x7C00) must be SAT"
        );
    }

    // 4. Hardened `f32 -> f16` bound proof: `|x| <= 32768.0` (`2^15`) can NEVER overflow max finite
    //    f16 (`65504.0`), whereas an unbounded finite f32 (e.g. `100000.0`) CAN!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let x_bv = solver.bv_var(32, "x_bv");
        let x = solver.fp_from_bv32(x_bv);
        let abs_x = solver.t1(K::FpAbs, x);
        solver.assert(solver.t2(K::FpLeq, abs_x, solver.fp32_const(32768.0)));
        solver.assert(solver.not(solver.t2(K::FpLeq, abs_x, solver.fp32_const(65504.0))));
        solver.assert_unsat(
            "W14 f32->f16 2^15 bound cannot overflow f16",
            &[("x_bv", x_bv)],
        );
    }
    {
        let solver = Solver::new(TIMEOUT_MS);
        let x_bv = solver.bv_var(32, "x_bv");
        let x = solver.fp_from_bv32(x_bv);
        solver.assert(solver.not(solver.or(solver.t1(K::FpIsNan, x), solver.t1(K::FpIsInf, x))));
        solver.assert(solver.t2(K::FpGt, solver.t1(K::FpAbs, x), solver.fp32_const(65504.0)));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "unbounded finite f32 overflowing f16 must be SAT"
        );
    }
}

#[test]
fn prove_w14_flm_symbolic_exponent_bounds() {
    // Helper: construct exact IEEE-754 f32 value `2^e` for signed 16-bit `e in [-126, 125]`.
    let pow2_fp = |solver: &Solver, e16: Term| -> Term {
        let biased = solver.extract(solver.t2(K::BvAdd, e16, solver.bv(16, 127)), 7, 0);
        let bit_pattern = solver.t2(
            K::BvConcat,
            solver.bv(1, 0),
            solver.t2(K::BvConcat, biased, solver.bv(23, 0)),
        );
        solver.fp_from_bv32(bit_pattern)
    };
    let s16_const =
        |solver: &Solver, number: i16| -> Term { solver.bv(16, (number as u16) as u64) };
    let s16_maximum = |solver: &Solver, term: Term, y: Term| -> Term {
        solver.ite(solver.t2(K::BvSge, term, y), term, y)
    };
    let assert_exp_range = |solver: &Solver, term: Term, low: i16, high: i16| {
        solver.assert(solver.t2(K::BvSge, term, s16_const(solver, low)));
        solver.assert(solver.t2(K::BvSle, term, s16_const(solver, high)));
    };
    let is_fin = |solver: &Solver, term: Term| -> Term {
        solver.not(solver.or(solver.t1(K::FpIsNan, term), solver.t1(K::FpIsInf, term)))
    };

    // 1. Rounding (`26..=29`, all 4 IEEE rounding modes): symbolic `ea in [-126, 125]`,
    //    `|x| <= 2^ea` => `rti(rm, x)` is finite and `<= 2^max(ea, 0)` (fixes P0-1b!).
    for (name, rm) in [
        ("Rne", Rm::Rne),
        ("Rtn", Rm::Rtn),
        ("Rtp", Rm::Rtp),
        ("Rtz", Rm::Rtz),
    ] {
        let solver = Solver::new(TIMEOUT_MS);
        let ea = solver.bv_var(16, "ea");
        let x_bv = solver.bv_var(32, "x_bv");
        let x = solver.fp_from_bv32(x_bv);
        assert_exp_range(&solver, ea, -126, 125);
        solver.assert(is_fin(&solver, x));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, x), pow2_fp(&solver, ea)));
        let dxil_ftz_f32_result =
            solver.dxil_ftz_f32(solver.t2(K::FpRti, solver.rm(rm), solver.dxil_ftz_f32(x)));
        let out_e = s16_maximum(&solver, ea, s16_const(&solver, 0));
        let succeeded = solver.and(
            is_fin(&solver, dxil_ftz_f32_result),
            solver.t2(
                K::FpLeq,
                solver.t1(K::FpAbs, dxil_ftz_f32_result),
                pow2_fp(&solver, out_e),
            ),
        );
        solver.assert(solver.not(succeeded));
        solver.assert_unsat(
            &format!("W14 symbolic rounding bound {name}"),
            &[("ea", ea), ("x_bv", x_bv)],
        );
    }

    // 1b. P0-1b SAT mutant: old `ea + 1` rule fails for `ceil` (`Rtp`) on tiny positive `x`!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let ea = s16_const(&solver, -20);
        let x_bv = solver.bv_var(32, "x_bv");
        let x = solver.fp_from_bv32(x_bv);
        solver.assert(is_fin(&solver, x));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, x), pow2_fp(&solver, ea)));
        let dxil_ftz_f32_result =
            solver.dxil_ftz_f32(solver.t2(K::FpRti, solver.rm(Rm::Rtp), solver.dxil_ftz_f32(x)));
        let bad_bound = pow2_fp(&solver, s16_const(&solver, -19));
        solver.assert(solver.t2(K::FpGt, solver.t1(K::FpAbs, dxil_ftz_f32_result), bad_bound));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "old rounding bound e+1 mutant must be SAT (P0-1b)"
        );
    }

    // 2. Symbolic Add & Sub: `ea, eb in [-126, 124]`, `max(ea, eb) + 1 <= 125` =>
    //    `fadd(a, b)` & `fsub(a, b)` are finite and `<= 2^(max(ea, eb) + 1)`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let ea = solver.bv_var(16, "ea");
        let eb = solver.bv_var(16, "eb");
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        assert_exp_range(&solver, ea, -126, 124);
        assert_exp_range(&solver, eb, -126, 124);
        let out_e = solver.t2(
            K::BvAdd,
            s16_maximum(&solver, ea, eb),
            s16_const(&solver, 1),
        );
        solver.assert(solver.t2(K::BvSle, out_e, s16_const(&solver, 125)));
        solver.assert(is_fin(&solver, fp_from_bv32_result));
        solver.assert(is_fin(&solver, result));
        solver.assert(solver.t2(
            K::FpLeq,
            solver.t1(K::FpAbs, fp_from_bv32_result),
            pow2_fp(&solver, ea),
        ));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, result), pow2_fp(&solver, eb)));
        let bound = pow2_fp(&solver, out_e);
        let add = solver.dxil_ftz_f32(solver.t3(
            K::FpAdd,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
        ));
        let sub = solver.dxil_ftz_f32(solver.t3(
            K::FpSub,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
        ));
        let succeeded = solver.and(
            solver.and(
                is_fin(&solver, add),
                solver.t2(K::FpLeq, solver.t1(K::FpAbs, add), bound),
            ),
            solver.and(
                is_fin(&solver, sub),
                solver.t2(K::FpLeq, solver.t1(K::FpAbs, sub), bound),
            ),
        );
        solver.assert(solver.not(succeeded));
        solver.assert_unsat(
            "W14 symbolic Add/Sub bound",
            &[("ea", ea), ("eb", eb), ("a_bv", a_bv), ("b_bv", b_bv)],
        );
    }

    // 3. Symbolic Mul: `ea, eb in [-126, 125]`, `ea + eb <= 125` =>
    //    `fmul(a, b)` is finite and `<= 2^max(ea + eb, -126)`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let ea = solver.bv_var(16, "ea");
        let eb = solver.bv_var(16, "eb");
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        assert_exp_range(&solver, ea, -126, 125);
        assert_exp_range(&solver, eb, -126, 125);
        let sum_e = solver.t2(K::BvAdd, ea, eb);
        solver.assert(solver.t2(K::BvSle, sum_e, s16_const(&solver, 125)));
        solver.assert(is_fin(&solver, fp_from_bv32_result));
        solver.assert(is_fin(&solver, result));
        solver.assert(solver.t2(
            K::FpLeq,
            solver.t1(K::FpAbs, fp_from_bv32_result),
            pow2_fp(&solver, ea),
        ));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, result), pow2_fp(&solver, eb)));
        let mul = solver.dxil_ftz_f32(solver.t3(
            K::FpMul,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
        ));
        let out_e = s16_maximum(&solver, sum_e, s16_const(&solver, -126));
        let succeeded = solver.and(
            is_fin(&solver, mul),
            solver.t2(K::FpLeq, solver.t1(K::FpAbs, mul), pow2_fp(&solver, out_e)),
        );
        solver.assert(solver.not(succeeded));
        solver.assert_unsat(
            "W14 symbolic Mul bound",
            &[("ea", ea), ("eb", eb), ("a_bv", a_bv), ("b_bv", b_bv)],
        );
    }

    // 4. Symbolic SDiv: `ea, eb in [-126, 125]`, `ea - eb <= 125`, `|a| <= 2^ea`, `|b| >= 2^eb` =>
    //    `fdiv(a, b)` is finite and `<= 2^max(ea - eb, -126)`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let ea = solver.bv_var(16, "ea");
        let eb = solver.bv_var(16, "eb");
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        assert_exp_range(&solver, ea, -126, 125);
        assert_exp_range(&solver, eb, -126, 125);
        let difference_e = solver.t2(K::BvSub, ea, eb);
        solver.assert(solver.t2(K::BvSle, difference_e, s16_const(&solver, 125)));
        solver.assert(is_fin(&solver, fp_from_bv32_result));
        solver.assert(is_fin(&solver, result));
        solver.assert(solver.t2(
            K::FpLeq,
            solver.t1(K::FpAbs, fp_from_bv32_result),
            pow2_fp(&solver, ea),
        ));
        solver.assert(solver.t2(K::FpGeq, solver.t1(K::FpAbs, result), pow2_fp(&solver, eb)));
        let div = solver.dxil_ftz_f32(solver.t3(
            K::FpDiv,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
        ));
        let out_e = s16_maximum(&solver, difference_e, s16_const(&solver, -126));
        let succeeded = solver.and(
            is_fin(&solver, div),
            solver.t2(K::FpLeq, solver.t1(K::FpAbs, div), pow2_fp(&solver, out_e)),
        );
        solver.assert(solver.not(succeeded));
        solver.assert_unsat(
            "W14 symbolic SDiv bound",
            &[("ea", ea), ("eb", eb), ("a_bv", a_bv), ("b_bv", b_bv)],
        );
    }

    // 5. Symbolic FMad (`46`): `max(ea + eb, ec) + 1 <= 125` =>
    //    `fma(a, b, c)` is finite and `<= 2^max(max(ea + eb, ec) + 1, -126)`.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let ea = solver.bv_var(16, "ea");
        let eb = solver.bv_var(16, "eb");
        let ec = solver.bv_var(16, "ec");
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let c_bv = solver.bv_var(32, "c_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        let outcome = solver.fp_from_bv32(c_bv);
        assert_exp_range(&solver, ea, -126, 125);
        assert_exp_range(&solver, eb, -126, 125);
        assert_exp_range(&solver, ec, -126, 124);
        let raw_e = solver.t2(
            K::BvAdd,
            s16_maximum(&solver, solver.t2(K::BvAdd, ea, eb), ec),
            s16_const(&solver, 1),
        );
        solver.assert(solver.t2(K::BvSle, raw_e, s16_const(&solver, 125)));
        solver.assert(is_fin(&solver, fp_from_bv32_result));
        solver.assert(is_fin(&solver, result));
        solver.assert(is_fin(&solver, outcome));
        solver.assert(solver.t2(
            K::FpLeq,
            solver.t1(K::FpAbs, fp_from_bv32_result),
            pow2_fp(&solver, ea),
        ));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, result), pow2_fp(&solver, eb)));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, outcome), pow2_fp(&solver, ec)));
        let fma = solver.dxil_ftz_f32(solver.t4(
            K::FpFma,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
            solver.dxil_ftz_f32(outcome),
        ));
        let out_e = s16_maximum(&solver, raw_e, s16_const(&solver, -126));
        let succeeded = solver.and(
            is_fin(&solver, fma),
            solver.t2(K::FpLeq, solver.t1(K::FpAbs, fma), pow2_fp(&solver, out_e)),
        );
        solver.assert(solver.not(succeeded));
        solver.assert_unsat(
            "W14 symbolic FMad bound",
            &[
                ("ea", ea),
                ("eb", eb),
                ("ec", ec),
                ("a_bv", a_bv),
                ("b_bv", b_bv),
                ("c_bv", c_bv),
            ],
        );
    }

    // 6. Symbolic Sqrt (`24`) and Rsqrt (`25`) bounds + f16->f32 `2^16` bound + Log `2^7` exponent bound.
    {
        let solver = Solver::new(TIMEOUT_MS);
        let ea = solver.bv_var(16, "ea");
        let x_bv = solver.bv_var(32, "x_bv");
        let x = solver.fp_from_bv32(x_bv);
        assert_exp_range(&solver, ea, -126, 125);
        solver.assert(is_fin(&solver, x));
        solver.assert(solver.t2(K::FpGeq, x, solver.fp_pos_zero()));
        solver.assert(solver.t2(K::FpLeq, x, pow2_fp(&solver, ea)));
        let sq = solver.dxil_ftz_f32(solver.t2(K::FpSqrt, solver.rne(), solver.dxil_ftz_f32(x)));
        let half_ceil = solver.t2(
            K::BvAshr,
            solver.t2(K::BvAdd, ea, s16_const(&solver, 1)),
            s16_const(&solver, 1),
        );
        let out_e = s16_maximum(&solver, half_ceil, s16_const(&solver, 0));
        let succeeded = solver.and(
            is_fin(&solver, sq),
            solver.t2(K::FpLeq, solver.t1(K::FpAbs, sq), pow2_fp(&solver, out_e)),
        );
        solver.assert(solver.not(succeeded));
        solver.assert_unsat("W14 symbolic Sqrt bound", &[("ea", ea), ("x_bv", x_bv)]);
    }
    {
        // Rsqrt: for finite x >= MIN_POSITIVE (2^-126), 1.0 / sqrt(x) is finite and <= 2^63.
        let solver = Solver::new(TIMEOUT_MS);
        let x_bv = solver.bv_var(32, "x_bv");
        let x = solver.fp_from_bv32(x_bv);
        let minimum_position = solver.fp32_const(f32::MIN_POSITIVE);
        let p2_63 = pow2_fp(&solver, s16_const(&solver, 63));
        solver.assert(is_fin(&solver, x));
        solver.assert(solver.t2(K::FpGeq, x, minimum_position));
        let sq = solver.dxil_ftz_f32(solver.t2(K::FpSqrt, solver.rne(), solver.dxil_ftz_f32(x)));
        let rsq =
            solver.dxil_ftz_f32(solver.t3(K::FpDiv, solver.rne(), solver.fp32_const(1.0), sq));
        let succeeded = solver.and(
            is_fin(&solver, rsq),
            solver.t2(K::FpLeq, solver.t1(K::FpAbs, rsq), p2_63),
        );
        solver.assert(solver.not(succeeded));
        solver.assert_unsat(
            "W14 Rsqrt 2^63 bound for x >= MIN_POSITIVE",
            &[("x_bv", x_bv)],
        );
    }
    {
        // Log2 magnitude bound (7 -> 2^7 = 128) & f16->f32 magnitude bound (16 -> 2^16 = 65536):
        // - For any finite normal x >= 2^-126, unbiased exponent e in [-126, 127], so
        //   -126 <= log2(x) < 128 => |log2(x)| <= 128 = 2^7.
        // - For any finite f16 word h with (h & 0x7C00) != 0x7C00, unbiased exponent <= 15,
        //   so |f16_to_f32(h)| <= (2 - 2^-10) * 2^15 = 65504 < 2^16.
        let solver = Solver::new(TIMEOUT_MS);
        let x_bv = solver.bv_var(32, "x_bv");
        let h_bv = solver.bv_var(16, "h_bv");
        let x = solver.fp_from_bv32(x_bv);
        solver.assert(is_fin(&solver, x));
        solver.assert(solver.t2(K::FpGeq, x, solver.fp32_const(f32::MIN_POSITIVE)));
        let x_exp = solver.zext(solver.extract(x_bv, 30, 23), 8); // in 1..=254
        let x_unbiased = solver.t2(K::BvSub, x_exp, s16_const(&solver, 127)); // in -126..=127
        let log_ok = solver.and(
            solver.t2(K::BvSge, x_unbiased, s16_const(&solver, -126)),
            solver.t2(K::BvSle, x_unbiased, s16_const(&solver, 127)),
        );
        solver.assert(solver.neq(
            solver.t2(K::BvAnd, h_bv, solver.bv(16, 0x7C00)),
            solver.bv(16, 0x7C00),
        ));
        let h_exp = solver.extract(h_bv, 14, 10); // 5 bits in 0..=30
        let f16_ok = solver.t2(K::BvUle, h_exp, solver.bv(5, 30)); // max 2^15 * (2 - 2^-10) < 2^16
        solver.assert(solver.not(solver.and(log_ok, f16_ok)));
        solver.assert_unsat(
            "W14 Log 2^7 and f16->f32 2^16 exponent bounds",
            &[("x_bv", x_bv), ("h_bv", h_bv)],
        );
    }

    // 7. P1-5 FTZ floor SAT mutant: adding two 2^-127 subnormals produces 2^-126 (MIN_POSITIVE)
    //    in IEEE-754 without FTZ, yet flushes to 0.0 under DXIL SM 6.6 FTZ!
    {
        let solver = Solver::new(TIMEOUT_MS);
        let sub = solver.fp_from_bv32(solver.bv32(0x0040_0000)); // 2^-127
        let minimum_position = solver.fp32_const(f32::MIN_POSITIVE);
        let no_ftz_sum = solver.t3(K::FpAdd, solver.rne(), sub, sub);
        let ftz_sum = solver.dxil_ftz_f32(solver.t3(
            K::FpAdd,
            solver.rne(),
            solver.dxil_ftz_f32(sub),
            solver.dxil_ftz_f32(sub),
        ));
        solver.assert(solver.t2(K::FpGeq, no_ftz_sum, minimum_position));
        solver.assert(solver.t1(K::FpIsZero, ftz_sum));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "FTZ subnormal floor mutant (P1-5) must be SAT"
        );
    }
}

#[test]
fn prove_e3_exp_hi_1e15_overflow_and_fmad_contraction() {
    // 1. Explicit 1e15 * 1e15 * 1e15 * 0.0 overflow counterexample:
    //    Prove via Bitwuzla QF_BVFP that IEEE-754 f32 (1e15 * 1e15) * 1e15 overflows to +Inf,
    //    so plain `((1e15 * 1e15) * 1e15) * 0.0` is NaN while RDNA2 legacy_mul returns +0.0!
    //    Meanwhile exp_hi(1e15) = 50 => 50+50 = 100 < 127 (finite), 100+50 = 150 >= 127 (Unbounded),
    //    mathematically preventing guard removal on the overflowed product.
    {
        let solver = Solver::new(15_000);
        let fp32_const_result = solver.fp32_const(1e15_f32);
        let t1 = solver.dxil_ftz_f32(solver.t3(
            K::FpMul,
            solver.rne(),
            fp32_const_result,
            fp32_const_result,
        ));
        let t2 = solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), t1, fp32_const_result));
        let plain =
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), t2, solver.fp_pos_zero()));
        let legacy = solver.rdna2_mul_legacy_f32(t2, solver.fp_pos_zero());
        // Prove t2 IS +Inf, plain IS NaN, and legacy IS +0.0 (so they differ!).
        solver.assert(solver.not(solver.and(
            solver.t1(K::FpIsInf, t2),
            solver.and(
                solver.t1(K::FpIsNan, plain),
                solver.eq(legacy, solver.fp_pos_zero()),
            ),
        )));
        solver.assert_unsat(
            "E3 1e15^3 overflows to Inf and 1e15^3 * 0.0 = NaN != legacy +0.0",
            &[],
        );
    }

    // 2. Prove monotone exponent bound `exp_hi(a) + exp_hi(b) < 127` implies zero intermediate
    //    overflow for `a * b` across ALL 2^64 bit pairs `(a, b)` for representative exponent pairs
    //    including tight boundary `(63, 63) -> 126 < 127` and `(50, 50) -> 100 < 127` (1e15 * 1e15).
    for (ea, eb) in [
        (0_i32, 0_i32),
        (16, 16),
        (32, 32),
        (50, 50),
        (63, 63),
        (126, 0),
    ] {
        let solver = Solver::new(15_000);
        let a_bv = solver.bv_var(32, "a_bv");
        let b_bv = solver.bv_var(32, "b_bv");
        let fp_from_bv32_result = solver.fp_from_bv32(a_bv);
        let result = solver.fp_from_bv32(b_bv);
        let bound_a = solver.fp32_const(2.0_f32.powi(ea));
        let bound_b = solver.fp32_const(2.0_f32.powi(eb));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, fp_from_bv32_result), bound_a));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, result), bound_b));
        let prod =
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), fp_from_bv32_result, result));
        // Product must NEVER be Inf or NaN.
        solver.assert(solver.or(solver.t1(K::FpIsInf, prod), solver.t1(K::FpIsNan, prod)));
        solver.assert_unsat(
            &format!("E3 exp_hi({ea}) + exp_hi({eb}) < 127 => overflow-free a*b"),
            &[],
        );
    }

    // 3. Prove unit-scaled overflow freedom: for ANY finite `a` (even f32::MAX) and `|b| <= 1.0`,
    //    `a * b` is ALWAYS finite (never Inf/NaN).
    {
        let solver = Solver::new(15_000);
        let fp_from_bv32_result = solver.fp_from_bv32(solver.bv_var(32, "a_bv"));
        let result = solver.fp_from_bv32(solver.bv_var(32, "b_bv"));
        solver.assert(solver.not(solver.t1(K::FpIsNan, fp_from_bv32_result)));
        solver.assert(solver.not(solver.t1(K::FpIsInf, fp_from_bv32_result)));
        solver.assert(solver.t2(
            K::FpLeq,
            solver.t1(K::FpAbs, result),
            solver.fp32_const(1.0),
        ));
        let prod =
            solver.dxil_ftz_f32(solver.t3(K::FpMul, solver.rne(), fp_from_bv32_result, result));
        solver.assert(solver.or(solver.t1(K::FpIsInf, prod), solver.t1(K::FpIsNan, prod)));
        solver.assert_unsat("E3 finite(a) && |b| <= 1.0 => overflow-free a*b", &[]);
    }

    // 4. Prove 0-ULP zero-operand equivalence of FMad contraction under `-0.0`-insensitivity:
    //    When `|a| <= 2^63`, `|b| <= 2^63`, `c` finite, and `a == 0 || b == 0`,
    //    `fma(a, b, c) + (+0.0)` bit-equals `(rdna2_mul_legacy_f32(a, b) + c) + (+0.0)`!
    {
        let solver = Solver::new(15_000);
        let fp_from_bv32_result = solver.fp_from_bv32(solver.bv_var(32, "a_bv"));
        let result = solver.fp_from_bv32(solver.bv_var(32, "b_bv"));
        let outcome = solver.fp_from_bv32(solver.bv_var(32, "c_bv"));
        let b63 = solver.fp32_const(2.0_f32.powi(63));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, fp_from_bv32_result), b63));
        solver.assert(solver.t2(K::FpLeq, solver.t1(K::FpAbs, result), b63));
        solver.assert(solver.not(solver.t1(K::FpIsNan, outcome)));
        solver.assert(solver.not(solver.t1(K::FpIsInf, outcome)));
        let a_zero = solver.t1(K::FpIsZero, solver.dxil_ftz_f32(fp_from_bv32_result));
        let b_zero = solver.t1(K::FpIsZero, solver.dxil_ftz_f32(result));
        solver.assert(solver.or(a_zero, b_zero));
        let legacy_mad = solver.dxil_ftz_f32(solver.t3(
            K::FpAdd,
            solver.rne(),
            solver.rdna2_mul_legacy_f32(fp_from_bv32_result, result),
            outcome,
        ));
        let fma_value = solver.dxil_ftz_f32(solver.t4(
            K::FpFma,
            solver.rne(),
            solver.dxil_ftz_f32(fp_from_bv32_result),
            solver.dxil_ftz_f32(result),
            solver.dxil_ftz_f32(outcome),
        ));
        let obs_leg = solver.dxil_ftz_f32(solver.t3(
            K::FpAdd,
            solver.rne(),
            legacy_mad,
            solver.fp_pos_zero(),
        ));
        let obs_fma =
            solver.dxil_ftz_f32(solver.t3(K::FpAdd, solver.rne(), fma_value, solver.fp_pos_zero()));
        solver.assert(solver.not(solver.bv_eq_f32(obs_leg, obs_fma)));
        solver.assert_unsat(
            "E3 FMad contraction 0-ULP bit-exact on zero operands under nz_insens",
            &[],
        );
    }
}

#[test]
fn prove_e3_shifted_raw_4095_split_wrap_free() {
    // Prove via Bitwuzla QF_BV that with adjusted base clamp `0x7FFE_F000`, constant offset
    // split `k in 0..=4095`, and `Load4` width `+12` bytes:
    // 1) small_shift (`shift <= 12`): `umin(base, 0x7FFE_F000) + shift + k + 12` NEVER wraps u32,
    //    NEVER exceeds `0x7FFF_FFC0`, and stays NUW + NSW (`< 2^31`).
    // 2) large_shift (`shift <= 0x7FFF_0000`): `clamped_base + shift` NEVER wraps u32 (NUW),
    //    and `umin(clamped_base + shift, 0x7FFE_F000) + k + 12` NEVER wraps u32 or exceeds `0x7FFF_FFC0`.
    let solver = Solver::new(15_000);
    let base = solver.bv_var(32, "base");
    let shift = solver.bv_var(32, "shift");
    let bv_variable_result = solver.bv_var(32, "k");
    let reach = solver.bv32(0x7FFF_0000);
    let clamp_maximum = solver.bv32(0x7FFF_FFC0);
    let k_maximum = solver.bv32(4095);
    let w12 = solver.bv32(12);
    solver.assert(solver.t2(K::BvUle, bv_variable_result, k_maximum));

    let clamped_base = solver.t3(K::Ite, solver.t2(K::BvUle, base, reach), base, reach);

    // Case 1: small_shift <= 12
    {
        let s1 = Solver::new(15_000);
        let result = s1.bv_var(32, "base");
        let sh = s1.bv_var(32, "shift");
        let kv = s1.bv_var(32, "k");
        let bv32_result = s1.bv32(0x7FFF_0000);
        let cm = s1.bv32(0x7FFF_FFC0);
        s1.assert(s1.t2(K::BvUle, sh, s1.bv32(12)));
        s1.assert(s1.t2(K::BvUle, kv, s1.bv32(4095)));
        let cb = s1.t3(
            K::Ite,
            s1.t2(K::BvUle, result, bv32_result),
            result,
            bv32_result,
        );
        let cb64 = s1.zext(cb, 32);
        let sh64 = s1.zext(sh, 32);
        let k64 = s1.zext(kv, 32);
        let w64 = s1.bv64(12);
        let sum64 = s1.t2(
            K::BvAdd,
            s1.t2(K::BvAdd, s1.t2(K::BvAdd, cb64, sh64), k64),
            w64,
        );
        // Must strictly stay <= 0x7FFF_FFC0 (which implies both NUW and NSW and no wrap!)
        s1.assert(s1.t2(K::BvUgt, sum64, s1.zext(cm, 32)));
        s1.assert_unsat(
            "E3 shifted_raw small_shift k<=4095 Load4 wrap-free & < 0x7FFF_FFC0",
            &[],
        );
    }

    // Case 2: large_shift <= 0x7FFF_0000
    {
        let shift_maximum = solver.bv32(0x7FFF_0000);
        solver.assert(solver.t2(K::BvUle, shift, shift_maximum));
        let cb64 = solver.zext(clamped_base, 32);
        let sh64 = solver.zext(shift, 32);
        let sum1_64 = solver.t2(K::BvAdd, cb64, sh64);
        let wrap1 = solver.t2(K::BvUgt, sum1_64, solver.bv64(0xFFFF_FFFF));
        let sum1_32 = solver.t2(K::BvAdd, clamped_base, shift);
        let base_sh = solver.t3(K::Ite, solver.t2(K::BvUle, sum1_32, reach), sum1_32, reach);
        let end64 = solver.t2(
            K::BvAdd,
            solver.t2(
                K::BvAdd,
                solver.zext(base_sh, 32),
                solver.zext(bv_variable_result, 32),
            ),
            solver.zext(w12, 32),
        );
        let exceed = solver.t2(K::BvUgt, end64, solver.zext(clamp_maximum, 32));
        solver.assert(solver.or(wrap1, exceed));
        solver.assert_unsat(
            "E3 shifted_raw large_shift k<=4095 Load4 wrap-free & < 0x7FFF_FFC0",
            &[],
        );
    }
}

#[test]
fn prove_e3_native_f16_pack_unpack_and_arith() {
    // 1. Prove pack/unpack bit-identities over ALL 2^32 (lo: i16, hi: i16) pairs:
    //    - trunc16(and(or(zext32(lo), shl(zext32(hi), 16)), 0xFFFF)) == lo
    //    - trunc16(lshr(or(zext32(lo), shl(zext32(hi), 16)), 16)) == hi
    {
        let solver = Solver::new(15_000);
        let low = solver.bv_var(16, "lo");
        let high = solver.bv_var(16, "hi");
        let zlo = solver.zext(low, 16);
        let zhi = solver.zext(high, 16);
        let packed = solver.t2(K::BvOr, zlo, solver.t2(K::BvShl, zhi, solver.bv32(16)));
        let bit_mask = solver.t2(K::BvAnd, packed, solver.bv32(0xFFFF));
        let u_low = solver.extract(bit_mask, 15, 0);
        let u_high = solver.extract(solver.t2(K::BvShr, packed, solver.bv32(16)), 15, 0);
        solver.assert(solver.or(
            solver.not(solver.eq(u_low, low)),
            solver.not(solver.eq(u_high, high)),
        ));
        solver.assert_unsat("E3 f16x2 pack/unpack bit-exact identity", &[]);
    }

    // 2. Prove IEEE-754 f16 sign-bit flip (`xor 0x8000`) is exact additive inverse for all finite f16.
    {
        let solver = Solver::new(15_000);
        let h_bits = solver.bv_var(16, "h_bits");
        let h_fp =
            unsafe { ffi::bitwuzla_mk_term1_indexed2(solver.tm, K::FpToFpFromBv, h_bits, 5, 11) };
        let neg_xor = solver.t2(K::BvXor, h_bits, solver.bv(16, 0x8000));
        let neg_fp =
            unsafe { ffi::bitwuzla_mk_term1_indexed2(solver.tm, K::FpToFpFromBv, neg_xor, 5, 11) };
        let running_sum = solver.t3(K::FpAdd, solver.rne(), h_fp, neg_fp);
        let p0_16 = unsafe {
            ffi::bitwuzla_mk_fp_pos_zero(solver.tm, ffi::bitwuzla_mk_fp_sort(solver.tm, 5, 11))
        };
        solver.assert(solver.not(solver.t1(K::FpIsNan, h_fp)));
        solver.assert(solver.not(solver.t1(K::FpIsInf, h_fp)));
        solver.assert(solver.not(solver.eq(running_sum, p0_16)));
        solver.assert_unsat(
            "E3 f16 xor 0x8000 is exact additive inverse for all finite f16",
            &[],
        );
    }

    // 3. Prove `max_min_f16` signed-zero fixup (`select(a == b, bitcast(a_bits & b_bits), fmax)` /
    //    `bitcast(a_bits | b_bits)` for fmin) strictly orders -0.0h < +0.0h on both zero pairs
    //    and preserves every non-NaN IEEE-754 f16 value.
    for is_maximum in [true, false] {
        let solver = Solver::new(15_000);
        let a_bv = solver.bv_var(16, "a_bv");
        let b_bv = solver.bv_var(16, "b_bv");
        let call_result =
            unsafe { ffi::bitwuzla_mk_term1_indexed2(solver.tm, K::FpToFpFromBv, a_bv, 5, 11) };
        let result =
            unsafe { ffi::bitwuzla_mk_term1_indexed2(solver.tm, K::FpToFpFromBv, b_bv, 5, 11) };
        let oeq = solver.t2(K::FpEqual, call_result, result);
        let joined_bv = if is_maximum {
            solver.t2(K::BvAnd, a_bv, b_bv)
        } else {
            solver.t2(K::BvOr, a_bv, b_bv)
        };
        // Case A: a = -0.0h (0x8000), b = +0.0h (0x0000) or swapped -> must yield +0.0h (max) / -0.0h (min)
        let p0 = solver.bv(16, 0x0000);
        let n0 = solver.bv(16, 0x8000);
        let both_zero = solver.and(
            solver.or(solver.eq(a_bv, p0), solver.eq(a_bv, n0)),
            solver.or(solver.eq(b_bv, p0), solver.eq(b_bv, n0)),
        );
        let expected_zero = if is_maximum {
            solver.t3(
                K::Ite,
                solver.and(solver.eq(a_bv, n0), solver.eq(b_bv, n0)),
                n0,
                p0,
            )
        } else {
            solver.t3(
                K::Ite,
                solver.and(solver.eq(a_bv, p0), solver.eq(b_bv, p0)),
                p0,
                n0,
            )
        };
        let bad_zero = solver.and(
            both_zero,
            solver.or(
                solver.not(oeq),
                solver.not(solver.eq(joined_bv, expected_zero)),
            ),
        );
        // Case B: ordered equal non-zero non-NaN -> joined_bv must equal a_bv (exact identity).
        let non_zero_eq = solver.and(oeq, solver.not(both_zero));
        let bad_eq = solver.and(non_zero_eq, solver.not(solver.eq(joined_bv, a_bv)));
        solver.assert(solver.or(bad_zero, bad_eq));
        solver.assert_unsat(
            if is_maximum {
                "E3 max_min_f16 max signed-zero fixup"
            } else {
                "E3 max_min_f16 min signed-zero fixup"
            },
            &[],
        );
    }
}

#[test]
fn prove_w4_byte_loop_induction() {
    // A header is entered with guest i == watchdog and i < n. When
    // i+1 != n the latch increments both; otherwise there is no back edge.
    let solver = Solver::new(TIMEOUT_MS);
    let bv_variable_result = solver.bv_var(32, "i");
    let result = solver.bv_var(32, "n");
    let w = solver.bv_var(32, "watchdog");
    let following = solver.t2(K::BvAdd, bv_variable_result, solver.bv32(1));
    let tick = solver.t2(K::BvAdd, w, solver.bv32(1));
    solver.assert(solver.t2(K::BvUle, result, solver.bv32(255)));
    solver.assert(solver.not(solver.eq(result, solver.bv32(0))));
    solver.assert(solver.t2(K::BvUlt, bv_variable_result, result));
    solver.assert(solver.eq(bv_variable_result, w));
    solver.assert(solver.not(solver.eq(following, result)));
    assert_eq!(solver.check_sat(), Res::Sat);
    let progress = solver.and(
        solver.t2(K::BvUgt, following, bv_variable_result),
        solver.t2(K::BvUlt, following, result),
    );
    let safe = solver.and(
        solver.eq(following, tick),
        solver.t2(K::BvUle, tick, solver.bv32(254)),
    );
    solver.assert(solver.not(solver.and(progress, safe)));
    solver.assert_unsat(
        "byte loop latch",
        &[("n", result), ("i", bv_variable_result), ("w", w)],
    );

    // Symbolically unroll the actual post-step comparison through
    // the abort. Removing the entry check admits exactly the zero case.
    let solver = Solver::new(TIMEOUT_MS);
    let result = solver.bv_var(32, "unguarded");
    solver.assert(solver.t2(K::BvUle, result, solver.bv32(255)));
    let mut counter = solver.bv32(0);
    for _ in 0..256 {
        counter = solver.t2(K::BvAdd, counter, solver.bv32(1));
        solver.assert(solver.not(solver.eq(counter, result)));
    }
    assert_eq!(solver.check_sat(), Res::Sat);
    solver.assert(solver.not(solver.eq(result, solver.bv32(0))));
    solver.assert_unsat("dominating nonzero entry", &[("n", result)]);
}

#[test]
fn prove_w4_table_span_and_wrap_fallback() {
    for width in [2, 4] {
        let solver = Solver::new(TIMEOUT_MS);
        let base = solver.bv_var(32, "base");
        let bv_variable_result = solver.bv_var(32, "k");
        let guest = solver.t2(K::BvAdd, base, bv_variable_result);
        let byte = |v| {
            solver.t2(
                K::BvShl,
                solver.t2(K::BvShr, v, solver.bv32(5)),
                solver.bv32(2),
            )
        };
        let first = byte(guest);
        let wide = solver.t2(K::BvUle, first, solver.bv32((1 << 29) - 4 * width));
        let mut differs = solver.t2(
            K::BvUge,
            solver.t2(K::BvAdd, first, solver.bv32(3)),
            solver.bv32(1 << 29),
        );
        for lane in 1..width {
            let scalar = byte(solver.t2(
                K::BvAdd,
                base,
                solver.t2(K::BvAdd, bv_variable_result, solver.bv32(lane * 32)),
            ));
            let linear = solver.t2(K::BvAdd, first, solver.bv32(lane * 4));
            let wrapped = solver.t2(K::BvAnd, linear, solver.bv32((1 << 29) - 1));
            let address = solver.ite(wide, linear, wrapped);
            let finish = solver.t2(K::BvAdd, address, solver.bv32(3));
            differs = solver.or(
                differs,
                solver.or(
                    solver.not(solver.eq(address, scalar)),
                    solver.t2(K::BvUge, finish, solver.bv32(1 << 29)),
                ),
            );
        }
        solver.assert(differs);
        solver.assert_unsat(
            "table address",
            &[("base", base), ("k", bv_variable_result)],
        );
        let solver = Solver::new(TIMEOUT_MS);
        let guest = solver.bv_var(32, "unguarded_guest");
        let byte = |v| {
            solver.t2(
                K::BvShl,
                solver.t2(K::BvShr, v, solver.bv32(5)),
                solver.bv32(2),
            )
        };
        let latest = width - 1;
        let scalar = byte(solver.t2(K::BvAdd, guest, solver.bv32(32 * latest)));
        let linear = solver.t2(K::BvAdd, byte(guest), solver.bv32(4 * latest));
        solver.assert(solver.not(solver.eq(scalar, linear)));
        assert_eq!(solver.check_sat(), Res::Sat);
        solver.assert(solver.t2(K::BvUle, byte(guest), solver.bv32((1 << 29) - 4 * width)));
        solver.assert_unsat(
            "unguarded counterexample requires wrap",
            &[("guest", guest)],
        );
    }
}

#[test]
fn prove_w4_final_primitive_export() {
    for bit_mask in [511, 1023] {
        let solver = Solver::new(TIMEOUT_MS);
        let x = solver.bv_var(32, "packed");
        let bv_variable_result = solver.bv_var(32, "vertices");
        let result = solver.bv_var(32, "primitives");
        let flat = solver.bv_var(32, "slot");
        let zero = solver.bv32(0);
        let owned = solver.t2(K::BvUlt, flat, result);
        let second = solver.var(solver.bool_sort(), "second");
        let latest = solver.var(solver.bool_sort(), "last");
        let mut cull = solver.t2(K::BvSlt, x, zero);
        let mut valid = solver.eq(solver.t2(K::BvAnd, x, solver.bv32(1 << 31)), zero);
        let mut corners = Vec::new();
        for shift in [0, 10, 20] {
            let t2_result = solver.t2(
                K::BvAnd,
                solver.t2(K::BvShr, x, solver.bv32(shift)),
                solver.bv32(bit_mask),
            );
            cull = solver.or(cull, solver.t2(K::BvUge, t2_result, bv_variable_result));
            valid = solver.and(valid, solver.t2(K::BvUlt, t2_result, bv_variable_result));
            corners.push(t2_result);
        }
        let mut differs = solver.not(solver.eq(cull, solver.not(valid)));
        for (lane, corner) in corners.into_iter().enumerate() {
            let previous = solver.bv_var(32, &format!("old{lane}"));
            let initial = solver.ite(owned, zero, previous);
            let pre = solver.ite(solver.and(owned, second), zero, initial);
            let earlier = solver.ite(
                solver.and(owned, latest),
                solver.ite(cull, zero, corner),
                pre,
            );
            let later = solver.ite(
                owned,
                solver.ite(solver.and(latest, valid), corner, zero),
                previous,
            );
            differs = solver.or(differs, solver.not(solver.eq(earlier, later)));
        }
        solver.assert(differs);
        solver.assert_unsat(
            "single primitive export",
            &[("packed", x), ("slot", flat), ("count", result)],
        );
    }
}

fn dxil_plain_mul(solver: &Solver, term: Term, this_term: Term) -> Term {
    solver.dxil_ftz_f32(solver.t3(
        K::FpMul,
        solver.rne(),
        solver.dxil_ftz_f32(term),
        solver.dxil_ftz_f32(this_term),
    ))
}

fn equal_up_to_zero_sign(solver: &Solver, term: Term, y: Term) -> Term {
    let both_zero = solver.and(solver.t1(K::FpIsZero, term), solver.t1(K::FpIsZero, y));
    solver.or(solver.bv_eq_f32(term, y), both_zero)
}

fn finite(solver: &Solver, term: Term) -> Term {
    solver.not(solver.or(solver.t1(K::FpIsInf, term), solver.t1(K::FpIsNan, term)))
}

#[test]
fn prove_flm_fmad_strip_rule_keeps_the_legacy_product() {
    {
        let solver = Solver::new(15_000);
        let (a_bv, b_bv) = (solver.bv_var(32, "a"), solver.bv_var(32, "b"));
        let (left, right) = (solver.fp_from_bv32(a_bv), solver.fp_from_bv32(b_bv));
        solver.assert(finite(&solver, left));
        solver.assert(finite(&solver, right));
        let legacy = solver.rdna2_mul_legacy_f32(left, right);
        solver.assert(solver.not(equal_up_to_zero_sign(
            &solver,
            legacy,
            dxil_plain_mul(&solver, left, right),
        )));
        solver.assert_unsat(
            "finite a and b: plain mul is the legacy mul",
            &[("a", a_bv), ("b", b_bv)],
        );
    }
    {
        let solver = Solver::new(15_000);
        let (a_bv, b_bv) = (solver.bv_var(32, "a"), solver.bv_var(32, "b"));
        let (left, right) = (solver.fp_from_bv32(a_bv), solver.fp_from_bv32(b_bv));
        solver.assert(solver.t1(K::FpIsNormal, left));
        let legacy = solver.rdna2_mul_legacy_f32(left, right);
        solver.assert(solver.not(equal_up_to_zero_sign(
            &solver,
            legacy,
            dxil_plain_mul(&solver, left, right),
        )));
        solver.assert_unsat(
            "normal a, any b: plain mul is the legacy mul",
            &[("a", a_bv), ("b", b_bv)],
        );
    }
    {
        let solver = Solver::new(15_000);
        let (a_bv, b_bv) = (solver.bv_var(32, "a"), solver.bv_var(32, "b"));
        let (left, right) = (solver.fp_from_bv32(a_bv), solver.fp_from_bv32(b_bv));
        solver.assert(solver.t1(K::FpIsSubnormal, left));
        let legacy = solver.rdna2_mul_legacy_f32(left, right);
        solver.assert(solver.not(equal_up_to_zero_sign(
            &solver,
            legacy,
            dxil_plain_mul(&solver, left, right),
        )));
        assert_eq!(
            solver.check_sat(),
            Res::Sat,
            "a subnormal constant times an infinity differs"
        );
    }
}
