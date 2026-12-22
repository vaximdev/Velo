//! Embeds the Windows manifest, version details and the Velo icon.

use std::{
    env, fs,
    io::BufReader,
    path::{Path, PathBuf},
    process::Command,
};

const NAME: &str = "velo-launcher";
const MARK: &str = "../../assets/brand/velo-mark.png";
const ICON_SIZES: [u32; 6] = [16, 24, 32, 48, 64, 256];
/// Graphics and input libraries the parked supervisor must not load eagerly.
const DELAYED: [&str; 3] = ["dxgi", "d3d12", "xinput1_4"];

fn manifest(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <assemblyIdentity version="{version}.0" processorArchitecture="amd64" name="Velo.VeloLauncher" type="win32"/>
  <description>Velo Launcher</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
</assembly>
"#
    )
}

fn resource_script(version: &str) -> String {
    let numbers = version.replace('.', ",");
    let mut strings = String::new();
    for (lookup_key, value) in [
        ("CompanyName", "Velo"),
        ("FileDescription", "Velo Launcher"),
        ("FileVersion", &format!("{version}.0")),
        ("InternalName", NAME),
        ("OriginalFilename", &format!("{NAME}.exe")),
        ("ProductName", "Velo"),
        ("ProductVersion", version),
    ] {
        strings += &format!("      VALUE \"{lookup_key}\", \"{value}\\0\"\n");
    }
    format!(
        r#"1 24 "{NAME}.manifest"
1 ICON "{NAME}.ico"

1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILEFLAGSMASK 0x3f
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
{strings}    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    )
}

/// How much of each pixel the V covers.
struct Mark {
    alpha: Vec<u8>,
    side: usize,
}

impl Mark {
    fn read() -> Self {
        let file = fs::File::open(MARK).expect("open the V mark");
        let mut reader = png::Decoder::new(BufReader::new(file))
            .read_info()
            .expect("read the V mark");
        let mut rgba = vec![0; reader.output_buffer_size().expect("size of the V mark")];
        let details = reader.next_frame(&mut rgba).expect("decode the V mark");
        assert!(
            details.color_type == png::ColorType::Rgba && details.width == details.height,
            "the V mark must be a square RGBA image"
        );
        Self {
            alpha: rgba.chunks_exact(4).map(|pixel| pixel[3]).collect(),
            side: details.width as usize,
        }
    }

    /// Average coverage of an area given as fractions of the mark's side.
    fn cover(&self, [x0, x1, y0, y1]: [f32; 4]) -> f32 {
        let side = self.side as f32;
        let cell = |amount: f32| (amount * side).clamp(0., side) as usize;
        let columns = cell(x0)..cell(x1);
        let table_rows = cell(y0)..cell(y1);
        let total = columns.len() * table_rows.len();
        if total == 0 {
            return 0.;
        }
        let running_sum: u32 = table_rows
            .flat_map(|table_row| &self.alpha[table_row * self.side..][columns.clone()])
            .map(|&item| u32::from(item))
            .sum();
        running_sum as f32 / (total as f32 * 255.)
    }

    /// Bottom-up BGRA image: the white V on a rounded near-black tile.
    fn tile(&self, size: u32) -> Vec<u8> {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&size.to_le_bytes());
        dib.extend_from_slice(&(size * 2).to_le_bytes()); // colour rows, then mask rows
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&[0; 24]);
        let n = size as f32;
        let radius = n * 0.2;
        // A wide margin would cost too much detail at taskbar sizes.
        let margin = if size <= 24 { 0.1 } else { 0.17 };
        let into_mark = |number: u32| (number as f32 / n - margin) / (1. - 2. * margin);
        let past_corner =
            |number: u32| ((number as f32 + 0.5 - n * 0.5).abs() - n * 0.5 + radius).max(0.);
        for index in (0..size).rev() {
            for this_index in 0..size {
                let edge = past_corner(this_index).hypot(past_corner(index));
                let opaque = (radius - edge + 0.5).clamp(0., 1.);
                let cover_result =
                    self.cover([this_index, this_index + 1, index, index + 1].map(into_mark));
                let shade = (11. + 236. * cover_result) as u8;
                dib.extend_from_slice(&[shade, shade, shade, (opaque * 255.) as u8]);
            }
        }
        // Unused one-bit mask, padded to four bytes a row.
        let bit_mask = size.div_ceil(32) * 4 * size;
        dib.resize(dib.len() + bit_mask as usize, 0);
        dib
    }
}

fn icon() -> Vec<u8> {
    let mark = Mark::read();
    let tiles = ICON_SIZES.map(|size| mark.tile(size));
    let mut ico = vec![0, 0, 1, 0, ICON_SIZES.len() as u8, 0];
    let mut displacement = 6 + 16 * ICON_SIZES.len();
    for (&size, tile) in ICON_SIZES.iter().zip(&tiles) {
        let edge = size as u8; // 256 is stored as 0
        ico.extend_from_slice(&[edge, edge, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(tile.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(displacement as u32).to_le_bytes());
        displacement += tile.len();
    }
    ico.extend(tiles.into_iter().flatten());
    ico
}

/// `rc.exe` of the newest installed Windows SDK, which is on the path only in a developer prompt.
fn sdk_compiler() -> Option<PathBuf> {
    let kits = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
    fs::read_dir(kits)
        .ok()?
        .flatten()
        .map(|version| version.path().join("x64/rc.exe"))
        .filter(|compiler| compiler.is_file())
        .max()
}

/// Uses whichever resource compiler is present: `llvm-rc` when cross-compiling
/// from Linux, `rc.exe` on Windows. Without one the build goes on, iconless.
fn compile(folder: &Path) -> Option<PathBuf> {
    let output = folder.join(format!("{NAME}.res"));
    let script = folder.join(format!("{NAME}.rc"));
    let microsoft: &[&str] = &["/nologo", "/fo"];
    let mut compilers = vec![
        (PathBuf::from("llvm-rc"), &["/FO"][..]),
        (PathBuf::from("rc.exe"), microsoft),
    ];
    compilers.extend(sdk_compiler().map(|compiler| (compiler, microsoft)));
    let located = compilers.iter().any(|(tool, flag_bits)| {
        let status = Command::new(tool)
            .current_dir(folder)
            .args(*flag_bits)
            .args([&output, &script])
            .status();
        status.is_ok_and(|this_status| this_status.success()) && output.is_file()
    });
    located.then_some(output)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={MARK}");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    println!("cargo:rustc-link-arg=delayimp.lib");
    for library in DELAYED {
        println!("cargo:rustc-link-arg=/DELAYLOAD:{library}.dll");
    }
    let Some(folder) = env::var_os("OUT_DIR").map(PathBuf::from) else {
        return;
    };
    let version = env!("CARGO_PKG_VERSION");
    let _ = fs::write(folder.join(format!("{NAME}.manifest")), manifest(version));
    let _ = fs::write(folder.join(format!("{NAME}.ico")), icon());
    let _ = fs::write(folder.join(format!("{NAME}.rc")), resource_script(version));
    if let Some(resources) = compile(&folder) {
        println!("cargo:rustc-link-arg={}", resources.display());
    }
}
