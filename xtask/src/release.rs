// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Making a release (docs/design/0042-releases-people-can-trust.md, sections 1, 3, 4 and 7), in two
//! steps, so that nobody has to trust the machine it is made on:
//!
//! 1. `cargo xtask build --for-release` builds the **parts**: everything a system is put together
//!    from, not signed. Anyone can build them again and get the same bytes, and GitHub does.
//! 2. `cargo xtask release FILE THEIRS` builds them once more, on the signing machine, and refuses to
//!    go on unless they are exactly THEIRS, the ones built elsewhere. Then it signs, with the keys
//!    locked in FILE, and makes the images, the update file and the list of it all.
//!
//! What is built for a release trusts the release keys and only those, which is checked here in the
//! parts themselves. Everything else built from this repository trusts the public test keys and
//! says that it is a development build.

use crate::{
    ARCHES, Parts, Toolchain, authenticode, datadisk, image, keys, qemu, repeat, secureboot, slot,
    write_out,
};
use pbr_crypto::rsa_key::SecretKey;
use pbr_deflate::{Level, zip::zip};
use pbr_release::{KeyList, NEW_KEYS, SigningKeys};
use std::fs;
use std::path::Path;

/// Where the parts go, and the release beside them.
const PARTS: &str = "build/for-release/parts";
const DONE: &str = "build/for-release/release";

/// The list of keys a release trusts, and the signatures that came with it if it replaced another
/// (`cargo xtask keys replace`).
const LIST: &str = "keys/release/keys.txt";
const LIST_SIGNATURES: &str = "keys/release/keys.txt.sig";

/// The name on the certificate that owners add to their firmware (note 0042, section 7).
pub const SECURE_BOOT_NAME: &str = "PrettyBigRock Secure Boot";
/// The name on a trial's certificate (`trial`), for whoever finds it in a PC's list later.
const TRIAL_NAME: &str = "PrettyBigRock Secure Boot TRIAL: remove after the test";
/// Where a trial goes.
const TRIAL: &str = "build/secure-boot-trial";
/// That certificate, in the release, and in the first folder of the disk the PC starts from, where
/// the firmware's setup screen can find it. (Our FAT32 writer makes only short names.)
const CERTIFICATE: &str = "PrettyBigRock-SecureBoot.cer";
const CERTIFICATE_ON_DISK: &str = "PBRBOOT.CER";

type Result<T = ()> = std::result::Result<T, String>;

/// What signs a release.
pub struct Signer {
    /// The release keys.
    pub keys: SigningKeys,
    /// The key for the UEFI loaders, from the same seed, and the name on its certificate.
    pub secure_boot: SecretKey,
    pub secure_boot_name: &'static str,
}

/// `cargo xtask build --for-release`: builds the parts, checks what they trust, and writes them out.
pub fn build(root: &Path, tc: &mut Toolchain) -> Result<Parts> {
    if !root.join(LIST).is_file() {
        return Err(format!(
            "there are no release keys yet: `cargo xtask keys new FILE {LIST}` makes them, in a \
             terminal of your own"
        ));
    }
    tc.for_release = true;
    let parts = Parts::build(root, tc, true)?;
    trusts_only(&parts, &read(root, LIST)?, include_bytes!("../../keys/test/keys.txt"))?;
    empty(root, PARTS)?;
    for (path, data) in files(&parts) {
        write_out(root, &format!("{PARTS}/{path}"), data)?;
    }
    println!("the parts of a release, not signed: {PARTS}");
    Ok(parts)
}

/// `cargo xtask release FILE THEIRS`.
pub fn run(root: &Path, tc: &mut Toolchain, args: &[String]) -> Result {
    let [locked, theirs] = args else {
        return Err(
            "release needs the locked key file, and a folder of the same release's parts, \
                    built somewhere else"
                .into(),
        );
    };
    let parts = build(root, tc)?;
    let theirs = Path::new(theirs);
    // Two names for one folder would always agree.
    let real = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()));
    if real(theirs)? == real(&root.join(PARTS))? {
        return Err(format!("{PARTS} was built here: it has to be a build from somewhere else"));
    }
    let differences = repeat::differences(&root.join(PARTS), theirs)?;
    if !differences.is_empty() {
        return Err(format!(
            "nothing was signed: what was built here isn't what was built there:\n  {}",
            differences.join("\n  ")
        ));
    }
    println!("built the same here as there");
    let list = read(root, LIST)?;
    let brought = match fs::read(root.join(LIST_SIGNATURES)) {
        Ok(signatures) => Some((list.clone(), signatures)),
        Err(_) => None,
    };
    let list = KeyList::parse(&list).map_err(|e| format!("{LIST}: {e}"))?;
    let signer = keys::unlock_signer(Path::new(locked), &list)?;
    let system_volume = datadisk::volume(image::SYSTEM_SECTORS * 512)?;
    let made = make(root, &parts, &signer, &list, brought.as_ref(), &system_volume)?;
    empty(root, DONE)?;
    for (name, data) in &made {
        if name.ends_with(".img") {
            fs::create_dir_all(root.join(DONE)).map_err(|e| format!("{DONE}: {e}"))?;
            image::write_sparse(&root.join(DONE).join(name), data)?;
            // Mostly zeros, so this is what people download. It isn't in the signed list: what comes
            // out of it is, whoever packs it (`tools/writer` checks that).
            let zip = zip(name, data, Level::Default).ok_or_else(|| format!("{name}: too big"))?;
            write_out(root, &format!("{DONE}/{name}.zip"), &zip)?;
        } else {
            write_out(root, &format!("{DONE}/{name}"), data)?;
        }
    }
    println!("the release: {DONE}");
    Ok(())
}

/// `cargo xtask secure-boot-trial`: a stick image and a certificate for trying Secure Boot on a real
/// PC (docs/design/0043-m8-tests-stages-and-release.md, section 4).
///
/// The key everything else here is signed with is public, so a PC that trusted it would start
/// anybody's program. This makes a new key, signs the loaders, and forgets it: only the certificate,
/// which can check a signature but not make one, is ever written down.
pub fn trial(root: &Path, tc: &Toolchain, cfg: &qemu::Config, work: &Path) -> Result {
    let parts = Parts::build(root, tc, true)?;
    let signer = Signer { secure_boot_name: TRIAL_NAME, ..keys::trial_signer()? };
    let list = KeyList::parse(include_bytes!("../../keys/test/keys.txt"))
        .map_err(|e| format!("the test keys: {e}"))?;
    let system_volume = datadisk::volume(image::SYSTEM_SECTORS * 512)?;
    let made = make(root, &parts, &signer, &list, None, &system_volume)?;
    let of = |end: &str| {
        let found = made.iter().find(|(name, _)| name.ends_with(end));
        found.map(|(_, data)| &data[..]).ok_or_else(|| format!("no {end} was made"))
    };
    let (stick, certificate) = (of("-stick.img")?, of(CERTIFICATE)?);
    println!("trying it in QEMU before it goes near a real PC");
    secureboot::trial(cfg, stick, certificate, work)?;
    empty(root, TRIAL)?;
    fs::create_dir_all(root.join(TRIAL)).map_err(|e| format!("{TRIAL}: {e}"))?;
    image::write_sparse(&root.join(TRIAL).join("secure-boot-trial.img"), stick)?;
    write_out(root, &format!("{TRIAL}/secure-boot-trial.cer"), certificate)?;
    println!("a stick for trying Secure Boot, and its certificate: {TRIAL}");
    println!(
        "Take the certificate out of the PC again afterwards (docs/roxy/harriet-secure-boot.md)."
    );
    Ok(())
}

/// The files of a release: the disk images, the update file, the certificate for Secure Boot, the
/// loaders' signatures (so that anyone can put them on loaders of their own building and get the
/// released ones), the image writer for each system, and the signed list of all those.
fn make(
    root: &Path,
    parts: &Parts,
    signer: &Signer,
    list: &KeyList,
    brought: Option<&(Vec<u8>, Vec<u8>)>,
    system_volume: &[u8],
) -> Result<Vec<(String, Vec<u8>)>> {
    let version = pbr_manifest::VERSION;
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    // The loaders first: they are in the manifest, so it can't be signed until they are.
    let mut loaders = Vec::new();
    for (arch, loader) in ARCHES.iter().zip(&parts.loaders) {
        let signature =
            authenticode::signature(loader, &signer.secure_boot, signer.secure_boot_name)?;
        loaders.push(authenticode::attach(loader, &signature)?);
        out.push((format!("{}.sig", arch.uefi_file), signature));
    }
    let certificate = authenticode::certificate(&signer.secure_boot, signer.secure_boot_name)?;

    let system = parts.system("", &loaders);
    let sign = |text: &[u8], list: &KeyList| keys::sign_text(&signer.keys, text, list);
    let (system, manifest, signatures) = slot::signed_by(root, version, &system, list, sign)?;
    let mut update =
        vec![("manifest", manifest.as_bytes()), ("manifest.sig", signatures.as_bytes())];
    // A machine that trusts the keys before these needs their successors' list, signed by the root
    // keys, to accept what they signed.
    if let Some((text, signatures)) = brought {
        update.extend([(NEW_KEYS[0], &text[..]), (NEW_KEYS[1], &signatures[..])]);
    }
    update.extend(system.iter().map(|(p, d)| (p.as_str(), *d)));
    let update = pbr_archive::build(&update).map_err(|e| format!("the update file: {e}"))?;
    out.push((format!("prettybigrock-{version}.pbu"), update));

    let mut on_disk: Vec<(String, &[u8])> = vec![
        ("PBR/A/manifest".into(), manifest.as_bytes()),
        ("PBR/A/manifest.sig".into(), signatures.as_bytes()),
        ("PBR/cmdline.txt".into(), b""),
        (CERTIFICATE_ON_DISK.into(), &certificate),
    ];
    on_disk.extend(system.iter().map(|(p, d)| (format!("PBR/A/{p}"), *d)));
    for (arch, loader) in ARCHES.iter().zip(&loaders) {
        on_disk.push((format!("EFI/BOOT/{}", arch.uefi_file), loader));
    }
    let on_disk: Vec<(&str, &[u8])> = on_disk.iter().map(|(p, d)| (p.as_str(), *d)).collect();
    for (kind, volume) in [("", None), ("-stick", Some(system_volume))] {
        let img = image::build(&image::Contents {
            mbr_code: &parts.mbr,
            bios_partition: &parts.bios,
            esp_files: &on_disk,
            system_volume: volume,
            version,
        })?;
        out.push((format!("prettybigrock-{version}{kind}.img"), img));
    }
    out.push((CERTIFICATE.into(), certificate));
    for (name, program) in &parts.writers {
        out.push((format!("prettybigrock-{version}-{name}"), program.clone()));
    }

    let all: slot::Files = out.iter().map(|(n, d)| (n.clone(), &d[..])).collect();
    let (_, manifest, signatures) = slot::signed_by(root, version, &all, list, sign)?;
    out.push((format!("prettybigrock-{version}.manifest"), manifest.into_bytes()));
    out.push((format!("prettybigrock-{version}.manifest.sig"), signatures.into_bytes()));
    Ok(out)
}

/// Every part by its name.
fn files(parts: &Parts) -> Vec<(String, &[u8])> {
    let mut out: Vec<(String, &[u8])> =
        vec![("bios-first.bin".into(), &parts.mbr), ("bios.bin".into(), &parts.bios)];
    for (i, arch) in ARCHES.iter().enumerate() {
        out.push((format!("{}/kernel.elf", arch.name), &parts.kernels[i]));
        out.push((format!("{}/startup.arc", arch.name), &parts.archives[i].plain));
        out.push((format!("{}/{}", arch.name, arch.uefi_file), &parts.loaders[i]));
    }
    if let Some(m) = &parts.ucode {
        out.extend(crate::microcode::esp_files(m));
    }
    out.extend(parts.fw.esp.iter().map(|(p, d)| (p.clone(), &d[..])));
    out.extend(parts.writers.iter().map(|(n, d)| (format!("writer/{n}"), &d[..])));
    out
}

/// Checks that each program that decides what may run (the loaders, the update service in the
/// start-up archives, and the image writer) has the release's key list in it, and that no part has any of the test keys:
/// one built with the wrong flags would accept what anybody signed.
fn trusts_only(parts: &Parts, list: &[u8], test: &[u8]) -> Result {
    let has = |data: &[u8], text: &[u8]| data.windows(text.len()).any(|w| w == text);
    let decides = |name: &str| {
        name == "bios.bin"
            || !name.ends_with(".elf") && name.contains(".arc")
            || name.ends_with(".EFI")
            || name.starts_with("writer/")
    };
    for (name, data) in files(parts) {
        if decides(&name) && !has(data, list) {
            return Err(format!("{name} doesn't have the release keys in it"));
        }
        // Each key's own line, so that a list with one of them in it is found as well.
        for key in test.split(|b| *b == b'\n').filter(|l| l.len() > 60) {
            if has(data, key) {
                return Err(format!("{name} trusts a public test key"));
            }
        }
    }
    Ok(())
}

fn read(root: &Path, path: &str) -> Result<Vec<u8>> {
    fs::read(root.join(path)).map_err(|e| format!("{path}: {e}"))
}

/// Removes what an earlier build left in `folder`, one of the two above, so that nothing old is
/// taken for part of this one.
fn empty(root: &Path, folder: &str) -> Result {
    match fs::remove_dir_all(root.join(folder)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{folder}: {e}")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Archives, firmware::Firmware, verified};
    use pbr_release::{Manifest, Trust};

    const TEST_LIST: &[u8] = include_bytes!("../../keys/test/keys.txt");
    /// Pretend release keys, and the root keys that go with them.
    const SEED: &[u8; 32] = b"pretend release keys, for a test";
    const ROOT: &[u8; 32] = b"pretend root keys, for the tests";

    fn list(version: u32) -> KeyList {
        let mut keys = SigningKeys::from_seed(Trust::Release, SEED).public(Trust::Release).to_vec();
        keys.extend(SigningKeys::from_seed(Trust::Root, ROOT).public(Trust::Root));
        KeyList { version, keys }
    }

    /// Parts that have `trusted` in them where the real ones have their key list.
    fn parts(trusted: &[u8]) -> Parts {
        let archive = |more: &[u8]| {
            let program = [b"update service ", trusted, more].concat();
            pbr_archive::build(&[("update", &program)]).unwrap()
        };
        Parts {
            kernels: vec![b"a kernel".to_vec(), b"another".to_vec()],
            archives: ARCHES
                .iter()
                .map(|_| Archives { tests: archive(b" tests"), plain: archive(b"") })
                .collect(),
            loaders: ARCHES
                .iter()
                .map(|_| {
                    let mut pe = crate::authenticode::tests::program(16 << 10);
                    pe[1024..1024 + trusted.len()].copy_from_slice(trusted);
                    pe
                })
                .collect(),
            mbr: vec![0x90; 440],
            bios: trusted.to_vec(),
            ucode: None,
            fw: Firmware { archive: Vec::new(), esp: Vec::new() },
            writers: vec![("writer.exe".into(), [b"MZ ", trusted].concat())],
        }
    }

    #[test]
    fn a_part_that_trusts_the_wrong_keys_is_found() {
        let ours = list(1).to_text();
        let ours = ours.as_bytes();
        assert_eq!(trusts_only(&parts(ours), ours, TEST_LIST), Ok(()));
        // Every part that decides what may run, one at a time.
        let no_keys = parts(b"");
        let mut p = parts(ours);
        p.bios = no_keys.bios;
        assert!(trusts_only(&p, ours, TEST_LIST).unwrap_err().starts_with("bios.bin doesn't"));
        for (i, arch) in ARCHES.iter().enumerate() {
            let no_keys = parts(b"");
            let mut p = parts(ours);
            p.loaders[i] = no_keys.loaders[i].clone();
            assert!(trusts_only(&p, ours, TEST_LIST).unwrap_err().contains(arch.uefi_file));
            let mut p = parts(ours);
            p.archives[i].plain = no_keys.archives[i].plain.clone();
            assert!(trusts_only(&p, ours, TEST_LIST).unwrap_err().contains("startup.arc"));
        }
        let mut p = parts(ours);
        p.writers = parts(b"").writers;
        assert!(trusts_only(&p, ours, TEST_LIST).unwrap_err().starts_with("writer/writer.exe"));
        // One test key is enough, in any part, beside the right ones.
        for key in std::str::from_utf8(TEST_LIST).unwrap().lines().skip(2) {
            let mut p = parts(ours);
            p.kernels[1].extend(key.bytes());
            assert!(trusts_only(&p, ours, TEST_LIST).unwrap_err().contains("public test key"));
        }
    }

    #[test]
    fn a_release_is_signed_whole_and_brings_its_keys() {
        let root = std::env::temp_dir().join(format!("pbr-release-{}", std::process::id()));
        let list = list(2);
        let text = list.to_text();
        let signer = keys::signer(SEED);
        let brought = (text.clone().into_bytes(), b"the root keys' signatures".to_vec());
        let parts = parts(text.as_bytes());
        let volume = vec![0x5A; 4096];
        let made = make(&root, &parts, &signer, &list, Some(&brought), &volume).unwrap();
        let _ = fs::remove_dir_all(&root);
        let of = |end: &str| -> &[u8] {
            let mut found = made.iter().filter(|(n, _)| n.ends_with(end));
            let one = &found.next().unwrap_or_else(|| panic!("no {end}")).1;
            assert!(found.next().is_none(), "two of {end}");
            one
        };
        // The release's own manifest lists everything else, and nothing else.
        let m = list.check_manifest(of(".manifest"), of(".manifest.sig")).unwrap();
        assert_eq!(m.files.len(), made.len() - 2);
        for (name, data) in made.iter().filter(|(n, _)| !n.contains(".manifest")) {
            assert_eq!(m.check_file(name, data), Ok(()), "{name}");
        }
        // Each image starts with loaders and a system those keys signed, and has the certificate.
        let certificate = of(CERTIFICATE);
        for end in ["-stick.img", &format!("{}.img", pbr_manifest::VERSION)] {
            let disk = of(end);
            let on_disk = |path: &str| {
                let (at, len) = verified::file(disk, path).unwrap();
                &disk[at..at + len]
            };
            assert_eq!(on_disk(CERTIFICATE_ON_DISK), certificate);
            let m: Manifest = list
                .check_manifest(on_disk("PBR/A/manifest"), on_disk("PBR/A/manifest.sig"))
                .unwrap();
            for f in &m.files {
                assert_eq!(m.check_file(&f.path, on_disk(&format!("PBR/A/{}", f.path))), Ok(()));
            }
            // Anyone's own loader and the published signature make the released one.
            for (arch, loader) in ARCHES.iter().zip(&parts.loaders) {
                let ours = authenticode::attach(loader, of(&format!("{}.sig", arch.uefi_file)));
                assert_eq!(on_disk(&format!("EFI/BOOT/{}", arch.uefi_file)), ours.unwrap());
            }
        }
        // The update brings the list, for machines that trust only the one before.
        let update = pbr_archive::Archive::parse(of(".pbu")).unwrap();
        assert_eq!(update.find(NEW_KEYS[0]).unwrap().data, brought.0);
        assert_eq!(update.find(NEW_KEYS[1]).unwrap().data, brought.1);
        assert!(update.find("manifest").is_some() && update.find("loader/bios.bin").is_some());
    }
}
