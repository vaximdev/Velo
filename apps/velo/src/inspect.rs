use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use velo_pe::implib::ImportLibrary;
use velo_pe::{ImageInfo, layout};

pub fn run(file: &Path, list_imports: bool, list_exports: bool) -> Result<()> {
    let payload = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let details =
        ImageInfo::parse(&payload).with_context(|| format!("parsing {}", file.display()))?;

    println!("file           {}", file.display());
    println!("blake3         {}", blake3::hash(&payload).to_hex());
    if let Some(cv) = &details.codeview {
        println!("pdb            {}  (key {})", cv.pdb_path, cv.symbol_key());
    }
    println!(
        "kind           {}",
        if details.is_dll() { "dll" } else { "exe" }
    );
    println!(
        "subsystem      {} ({})",
        details.subsystem,
        details.subsystem_name()
    );
    println!(
        "image base     {:#x}  size {:#x}",
        details.image_base, details.size_of_image
    );
    println!("entry rva      {:#x}", details.entry_rva);
    println!(
        "stack          reserve {:#x} commit {:#x}",
        details.stack_reserve, details.stack_commit
    );
    println!(
        "dll flags      {:#06x}{}",
        details.dll_characteristics,
        dll_flags(details.dll_characteristics)
    );
    println!(
        "relocations    {}   exception table {}   load config {}",
        yes(details.has_relocations),
        yes(details.has_exception_table),
        yes(details.has_load_config)
    );
    if let Some(tls) = &details.tls {
        println!("tls            {} callback(s)", tls.callback_rvas.len());
    }

    println!("\nsections");
    for section in &details.sections {
        println!(
            "  {:<8} rva {:#010x} vsize {:#010x} raw {:#010x} flags {:#010x}",
            section.name.trim_end_matches('\0'),
            section.rva,
            section.virtual_size,
            section.file_size,
            section.characteristics
        );
    }

    println!(
        "\nimports        {} functions from {} DLLs",
        details.import_count(),
        details.imports.len()
    );
    for import in &details.imports {
        println!("  {:<48} {:>5}", import.dll, import.entries.len());
        if list_imports {
            for this_entry in &import.entries {
                println!("      {}", this_entry.symbol);
            }
        }
    }
    if !details.delay_imports.is_empty() {
        println!("\ndelay-load imports");
        for delay_import in &details.delay_imports {
            println!(
                "  {:<48} {:>5}",
                delay_import.dll,
                delay_import.entries.len()
            );
            if list_imports {
                for this_entry in &delay_import.entries {
                    println!("      {}", this_entry.symbol);
                }
            }
        }
    }

    println!("\nexports        {}", details.exports.len());
    if list_exports {
        for export in &details.exports {
            let name = export.name.as_deref().unwrap_or("(by ordinal)");
            match (&export.rva, &export.forward) {
                (_, Some(fwd)) => println!("  {:>5}  {name} -> {fwd}", export.ordinal),
                (Some(image_offset), _) => {
                    println!("  {:>5}  {name}  {image_offset:#x}", export.ordinal)
                }
                _ => println!("  {:>5}  {name}", export.ordinal),
            }
        }
    }
    Ok(())
}

pub fn lib_exports(lib: &Path, list: bool) -> Result<()> {
    let payload = fs::read(lib).with_context(|| format!("reading {}", lib.display()))?;
    let parsed =
        ImportLibrary::parse(&payload).with_context(|| format!("parsing {}", lib.display()))?;
    let mut by_library: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for import in &parsed.imports {
        by_library
            .entry(import.dll.to_ascii_lowercase())
            .or_default()
            .push(import.export.to_string());
    }
    println!(
        "{} exports from {} DLLs ({} other members)",
        parsed.imports.len(),
        by_library.len(),
        parsed.other_members
    );
    for (library, names) in &by_library {
        println!("{library:<60} {:>5}", names.len());
        if list {
            for name in names {
                println!("    {name}");
            }
        }
    }
    Ok(())
}

fn yes(flag: bool) -> &'static str {
    if flag { "yes" } else { "no" }
}

fn dll_flags(number: u16) -> String {
    use layout::dll_flags::*;
    let names = [
        (HIGH_ENTROPY_VA, "high-entropy-va"),
        (DYNAMIC_BASE, "dynamic-base"),
        (FORCE_INTEGRITY, "force-integrity"),
        (NX_COMPAT, "nx"),
        (APPCONTAINER, "appcontainer"),
        (GUARD_CF, "cfg"),
    ];
    let set: Vec<_> = names
        .iter()
        .filter(|(f, _)| number & f != 0)
        .map(|(_, n)| *n)
        .collect();
    if set.is_empty() {
        String::new()
    } else {
        format!("  ({})", set.join(", "))
    }
}
