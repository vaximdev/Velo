import os
from pathlib import Path
import subprocess
import tempfile


def edit(path, old, new):
    text = path.read_text()
    if text.count(old) != 1:
        raise RuntimeError(f"expected one occurrence of {old!r} in {path}")
    path.write_text(text.replace(old, new))


def expect_failure(command, message, **env):
    result = subprocess.run(command, env={**os.environ, **env}, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if result.returncode == 0 or message not in result.stdout or "1 failed" not in result.stdout:
        raise RuntimeError(result.stdout)
    print(f"Rejected as expected: {message}")


def main():
    repo = Path(__file__).resolve().parents[3]
    base = Path(os.environ.get("VELO_CQ_ROOT", repo.parent))
    cargo = [base / "tools/cargo_slot.sh", "--base", base / "target-shared-tests",
             "--", "test", "--locked", "-p", "velo-shader"]
    with tempfile.TemporaryDirectory(prefix="rr-raw-controls-") as scratch:
        with tempfile.TemporaryFile() as archive:
            subprocess.run(["git", "archive", "HEAD"], cwd=repo, stdout=archive, check=True)
            archive.seek(0)
            subprocess.run(["tar", "xf", "-"], cwd=scratch, stdin=archive, check=True)
        os.chdir(scratch)
        emit = Path("crates/velo-shader/src/emit")
        lower = emit / "lower/rr_raw.rs"
        edit(emit / "by_hash/rr_raw.rs", "        return false;",
             "        f.u64(RR_RAW_TAG); return true;")
        edit(lower, "        if self.raw.hash == MATERIAL\n",
             "        if self.raw.hash == MATERIAL && inst.machine.offset == 0x3be4 {\n"
             "            return Ok(self.s.m.bool(false));\n"
             "        }\n        if self.raw.hash == MATERIAL\n")
        edit(lower, "v[channel], eight", "v[1 - channel], eight")
        edit(lower, "Ok(m.select(c, adaptive, tagged, r))", "Ok(r)")
        os.environ["VELO_RR_RAW_REQUIRE"] = "1"
        subprocess.run(cargo + ["--lib", "--test", "rr_raw_siblings", "--no-run"], check=True)
        expect_failure(cargo + ["--lib", "rr_raw_is_scoped"], "raw tag on stock fd8393c7")
        expect_failure(cargo + ["--lib", "rr_raw_restoring"], "unrelated edit in f0c91b4d")
        test = cargo + ["--test", "rr_raw_siblings"]
        expect_failure(test + ["rr_raw_pcg"], "PCG seed or channel order for fd8393c7")
        expect_failure(test + ["rr_raw_cull_immediates"], "adaptive tag for 744")


if __name__ == "__main__":
    main()
