#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
dxc="${DXC:-dxc}"
dxv="${DXV:-$(dirname "$dxc")/dxv}"
out="$root/dxil"
[[ -x "$dxc" ]] || { echo "dxc not found at $dxc" >&2; exit 1; }
[[ -x "$dxv" ]] || { echo "dxv not found at $dxv" >&2; exit 1; }
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
build() {
    local name="$1" profile="$2" entry="$3" file="$4" rootsig="$5"
    shift 5
    "$dxc" -nologo -HV 2021 -O3 -Qstrip_debug -Qstrip_reflect -WX \
        -T "$profile" -E "$entry" -I "$root/hlsl" "$@" \
        -Fo "$stage/$name.dxil" "$root/hlsl/$file"
    "$dxv" "$stage/$name.dxil" >/dev/null
    if [[ "$rootsig" == yes ]]; then
        "$dxc" -nologo -dumpbin -extractrootsignature -Fo "$stage/$name.rootsig" "$stage/$name.dxil" >/dev/null
        [[ -s "$stage/$name.rootsig" ]] || { echo "empty root signature for $name" >&2; exit 1; }
    fi
}
build ui_vs vs_6_0 vs_quad ui.hlsl yes
build ui_ps ps_6_0 ps_ui ui.hlsl no
build glass_down cs_6_0 cs_down glass.hlsl yes
build glass_up cs_6_0 cs_up glass.hlsl yes
build resolve cs_6_0 cs_resolve resolve.hlsl yes -D RESOLVE_ENTRY
"$dxc" --version > "$stage/DXC_VERSION.txt"
[[ -s "$stage/DXC_VERSION.txt" ]] || { echo "dxc --version printed nothing" >&2; exit 1; }
(cd "$stage" && sha256sum ./*.dxil ./*.rootsig | sed 's#  \./#  #' > SHA256SUMS)
expected="glass_down.dxil glass_down.rootsig glass_up.dxil glass_up.rootsig resolve.dxil resolve.rootsig ui_ps.dxil ui_vs.dxil ui_vs.rootsig"
actual="$(cd "$stage" && ls ./*.dxil ./*.rootsig | sed 's#^\./##' | sort | tr '\n' ' ' | sed 's/ $//')"
[[ "$actual" == "$expected" ]] || { echo "unexpected outputs: $actual" >&2; exit 1; }
mkdir -p "$out"
find "$out" -mindepth 1 -maxdepth 1 \( -name '*.dxil' -o -name '*.rootsig' -o -name SHA256SUMS -o -name DXC_VERSION.txt \) -delete
cp "$stage"/*.dxil "$stage"/*.rootsig "$stage/SHA256SUMS" "$stage/DXC_VERSION.txt" "$out/"
cat "$out/SHA256SUMS"
