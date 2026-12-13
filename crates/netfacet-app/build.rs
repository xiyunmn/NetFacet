use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=assets/NetFacet.ico");
    println!("cargo:rerun-if-changed=assets/NetFacet.svg");
    println!("cargo:rerun-if-changed=assets/NetFacet-small.svg");
    println!("cargo:rerun-if-changed=assets/NetFacet.png");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // Windows defaults the PE main-thread stack reserve to 1 MiB (whereas Rust worker threads use
    // 2 MiB and macOS/Linux main threads default to 8 MiB). GPUI's layout/prepaint/paint recursion
    // plus gpui-component controls, DirectWrite/D3D11/IME frames, and unoptimized debug builds
    // need more headroom than 1 MiB. Combined with keeping all netfacet-app render frames small,
    // reserve a bounded 4 MiB main-thread stack on Windows.
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=netfacet-app=/STACK:4194304");
    } else {
        println!("cargo:rustc-link-arg-bin=netfacet-app=-Wl,--stack,4194304");
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("assets").join("NetFacet.ico");
    let ico_bytes = match fs::read(&ico_path) {
        Ok(b) => b,
        Err(err) => {
            println!("cargo:warning=failed to read {}: {err}", ico_path.display());
            return;
        }
    };

    let res_bytes = match build_win32_icon_res(&ico_bytes) {
        Ok(b) => b,
        Err(err) => {
            println!("cargo:warning=failed to build NetFacet icon resource: {err}");
            return;
        }
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("netfacet_icon.res");
    fs::write(&res_path, &res_bytes).expect("write netfacet_icon.res");

    // Link embedded multi-resolution icon into the desktop executable binary only.
    println!(
        "cargo:rustc-link-arg-bin=netfacet-app={}",
        res_path.display()
    );
}

/// Builds a standards-compliant 32-bit Windows `.res` resource file containing
/// `RT_ICON` (type 3, IDs 1..=N) and `RT_GROUP_ICON` (type 14, ID 1) directly
/// from an `.ico` payload without requiring external rc.exe or third-party crates.
fn build_win32_icon_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    if ico.len() < 6 {
        return Err("ICO file too short".into());
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let img_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || img_type != 1 || count == 0 {
        return Err("invalid ICO header".into());
    }
    let dir_end = 6 + count * 16;
    if ico.len() < dir_end {
        return Err("ICO directory truncated".into());
    }

    let mut res = Vec::with_capacity(ico.len() + 1024);

    // 32-byte Win32 RES magic header (empty resource with numeric type 0, name 0).
    write_res_entry(&mut res, 0, 0, 0, 0, &[]);

    // Build RT_GROUP_ICON payload (6-byte header + 14-byte GRPICONDIRENTRY per icon).
    let mut group_data = Vec::with_capacity(6 + count * 14);
    group_data.extend_from_slice(&0u16.to_le_bytes());
    group_data.extend_from_slice(&1u16.to_le_bytes());
    group_data.extend_from_slice(&(count as u16).to_le_bytes());

    for i in 0..count {
        let entry_off = 6 + i * 16;
        let entry = &ico[entry_off..entry_off + 16];
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        if offset.checked_add(size).is_none_or(|end| end > ico.len()) {
            return Err(format!("ICO entry {i} out of bounds"));
        }
        let icon_id = (i + 1) as u16;
        // RT_ICON = 3
        write_res_entry(
            &mut res,
            3,
            icon_id,
            0x0030,
            0x0409,
            &ico[offset..offset + size],
        );

        // GRPICONDIRENTRY: first 12 bytes of ICONDIRENTRY + 2-byte resource ID.
        group_data.extend_from_slice(&entry[0..12]);
        group_data.extend_from_slice(&icon_id.to_le_bytes());
    }

    // RT_GROUP_ICON = 14, resource ID = 1
    write_res_entry(&mut res, 14, 1, 0x0030, 0x0409, &group_data);
    Ok(res)
}

fn write_res_entry(
    out: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    mem_flags: u16,
    lang_id: u16,
    data: &[u8],
) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // TYPE numeric marker
    out.extend_from_slice(&type_id.to_le_bytes()); // TYPE id
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // NAME numeric marker
    out.extend_from_slice(&name_id.to_le_bytes()); // NAME id
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&mem_flags.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&lang_id.to_le_bytes()); // LanguageId
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}
