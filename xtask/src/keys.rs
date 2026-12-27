// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The keys that sign releases (docs/design/0042-releases-people-can-trust.md, sections 3 and 4):
//! making them, keeping them, and signing with them.
//!
//! There are two pairs, each kept as a **seed**, 32 random bytes from which its keys are made
//! (`SigningKeys::from_seed`):
//! - the **release** seed is kept in a file, locked with a passphrase. Guessing is the only way
//!   in, so the passphrase is seven random words (77 bits), and each guess costs [`MEMORY_KIB`] of
//!   memory and seconds of work (Argon2id). The file can be kept anywhere;
//! - the **root** seed is never stored on a computer. It is shown once, as 24 words with a check
//!   word on every line, to be copied onto paper, and typed back to show that the copy is right.
//!
//! Seeds, keys and what is typed are held in memory that is wiped (`Secret`), and never written to a
//! file or passed on a command line, where other programs could see them. What has to be shown
//! once is cleared from the terminal afterwards.

use crate::release::{SECURE_BOOT_NAME, Signer};
use pbr_crypto::argon2::{self, Params};
use pbr_crypto::poly1305 as aead;
use pbr_crypto::rsa_key::SecretKey;
use pbr_crypto::sha2::Sha256;
use pbr_crypto::sha3::Shake256;
use pbr_crypto::wipe::Secret;
use pbr_release::text::{Lines, base64, number, put_base64};
use pbr_release::{KeyList, Manifest, SigningKeys, Trust};
use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

type Result<T = ()> = std::result::Result<T, String>;

/// BIP 39's English list (`data/words/README.md`): 2,048 words, so each is 11 bits.
static WORDS: &str = include_str!("../../data/words/english.txt");
const PASSPHRASE_WORDS: usize = 7;
/// The root words: four lines of six, and a seventh on each that checks it.
const LINES: usize = 4;
const ON_A_LINE: usize = 6;

/// What unlocking costs: a gibibyte, gone over three times (more than RFC 9106 asks where memory
/// is short), which takes seconds here and can't be done many at a time on a graphics card.
const MEMORY_KIB: u32 = 1 << 20;
const PASSES: u32 = 3;
const LANES: u32 = 4;

/// The seed of the test keys, which sign everything that isn't a release. It is no secret, so that
/// anyone can sign a system they built themselves (note 0042, decision 11).
const TEST_SEED: &[u8; 32] = b"PrettyBigRock test keys, public!";
/// The seed of the test release keys that come after those, as public: the boot tests' update is
/// signed with them, and brings the list that names them.
const NEXT_TEST_SEED: &[u8; 32] = b"PrettyBigRock test keys, second!";

/// Whoever is at the keyboard. A trait, so that the tests can play them.
trait Person {
    fn say(&mut self, text: &str);
    /// Asks for a line. If `hidden`, what is typed isn't shown.
    fn ask(&mut self, question: &str, hidden: bool) -> Result<Secret>;
}

/// The real one.
struct Terminal;

impl Person for Terminal {
    fn say(&mut self, text: &str) {
        println!("{text}");
    }

    fn ask(&mut self, question: &str, hidden: bool) -> Result<Secret> {
        print!("{question} ");
        std::io::stdout().flush().map_err(|e| e.to_string())?;
        let echo = |on: &str| Command::new("stty").arg(on).stdin(Stdio::inherit()).status();
        if hidden && !echo("-echo").is_ok_and(|s| s.success()) {
            return Err("can't stop the terminal showing what is typed (stty)".into());
        }
        // (A fixed size, since a buffer that grows leaves copies of itself behind.)
        let mut line = Secret::zeros(1024);
        let mut len = 0;
        let mut input = std::io::stdin().lock();
        let read = loop {
            let mut byte = [0u8];
            match input.read(&mut byte) {
                Ok(0) if len == 0 => break Err("nothing was typed".to_string()),
                Ok(0) => break Ok(()),
                Ok(_) if byte[0] == b'\n' => break Ok(()),
                Ok(_) if len == line.len() => break Err("that is far too long".into()),
                Ok(_) => {
                    line[len] = byte[0];
                    len += 1;
                }
                Err(e) => break Err(e.to_string()),
            }
        };
        // Whatever happened, the terminal is put back.
        if hidden {
            let _ = echo("echo");
            println!();
        }
        read?;
        Ok(Secret::copy_of(&line[..len]))
    }
}

/// `cargo xtask keys ...`.
pub fn run(args: &[String]) -> Result {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["new", file, list] => {
            at_a_terminal()?;
            let (file, list) = (Path::new(file), Path::new(list));
            can_be_made(&[file, list])?;
            let made = new_keys(&mut Terminal, MEMORY_KIB);
            clear_screen();
            let (locked, keys) = made?;
            write_new(file, locked.as_bytes())?;
            write_new(list, keys.as_bytes())?;
            println!("\n{} holds the release keys, locked; keep copies of it.", file.display());
            println!("{} is the public list: it belongs in the repository.", list.display());
            Ok(())
        }
        ["check", file, list] => {
            at_a_terminal()?;
            let keys = unlock_file(&mut Terminal, Path::new(file))?;
            belongs(&keys, &read_list(Path::new(list))?)?;
            println!("the passphrase opens it, and its keys are in the list");
            Ok(())
        }
        ["check-root", list] => {
            at_a_terminal()?;
            let seed = ask_root(&mut Terminal)?;
            let keys = SigningKeys::from_seed(Trust::Root, seed_array(&seed)?);
            in_list(&keys, Trust::Root, &read_list(Path::new(list))?)?;
            println!("the words are right: these are the list's root keys");
            Ok(())
        }
        ["replace", list, file, new] => {
            at_a_terminal()?;
            let old = read_list(Path::new(list))?;
            let signatures = format!("{new}.sig");
            let paths = [file, new, &signatures].map(Path::new);
            can_be_made(&paths)?;
            let made = replace_release_keys(&mut Terminal, &old, MEMORY_KIB);
            clear_screen();
            let (locked, keys, signed) = made?;
            for (path, text) in paths.iter().zip([locked, keys, signed]) {
                write_new(path, text.as_bytes())?;
            }
            println!("\n{file} holds the new release keys, locked; keep copies of it.");
            println!("{new} and {signatures} belong in the repository, in place of the old list.");
            println!("The old release keys count until a machine has installed an update with it.");
            Ok(())
        }
        _ => Err("keys needs `new FILE LIST`, `check FILE LIST`, `check-root LIST` or `replace \
                  LIST FILE NEWLIST`"
            .into()),
    }
}

/// `cargo xtask sign MANIFEST FILE LIST`: signs a manifest with the release keys locked in FILE,
/// which must be the ones LIST trusts, and writes MANIFEST.sig.
pub fn sign(args: &[String]) -> Result {
    let [manifest, file, list] = args else {
        return Err("sign needs a manifest, the locked key file, and the key list".into());
    };
    let text = fs::read(manifest).map_err(|e| format!("{manifest}: {e}"))?;
    let m = Manifest::parse(&text).map_err(|e| format!("{manifest}: {e}"))?;
    let list = read_list(Path::new(list))?;
    if m.keys != list.version {
        return Err(format!(
            "the manifest asks for version {} of the key list, not {}",
            m.keys, list.version
        ));
    }
    println!(
        "{} files of version {}, security number {}, dated {}",
        m.files.len(),
        m.version,
        m.security,
        m.date
    );
    at_a_terminal()?;
    let keys = unlock_file(&mut Terminal, Path::new(file))?;
    let signatures = sign_text(&keys, &text, &list)?;
    let out = format!("{manifest}.sig");
    fs::write(&out, signatures).map_err(|e| format!("{out}: {e}"))?;
    println!("signed: {out}");
    Ok(())
}

/// Checks, before anyone copies words onto paper, that the files can be made at the end: none is
/// there yet, for keys are never written over (a lost one can't be made again), and each can be
/// written, which is found out by doing it. Makes the folders they go in.
fn can_be_made(paths: &[&Path]) -> Result {
    if let Some(p) = paths.iter().find(|p| p.exists()) {
        return Err(format!("{} is already there; keys are never written over", p.display()));
    }
    for path in paths {
        let fail = |e: std::io::Error| format!("{}: {e}; nothing was made", path.display());
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).map_err(fail)?;
        }
        fs::File::create_new(path).and_then(|_| fs::remove_file(path)).map_err(fail)?;
    }
    Ok(())
}

/// Clears the screen and what can be scrolled back to: words that open keys were on it.
fn clear_screen() {
    print!("\x1b[H\x1b[2J\x1b[3J");
}

/// The Secure Boot key that comes from `seed`, a release seed (note 0042, section 7): another key the
/// locked file holds without being any longer. Its bytes come from SHAKE256, as the signing keys' do,
/// under a name of their own, so that no two of them tell anything about each other.
fn secure_boot_key(seed: &[u8; 32]) -> SecretKey {
    let mut h = Shake256::new();
    h.update(b"PrettyBigRock Secure Boot key 1 ");
    h.update(seed);
    SecretKey::new(|out| h.squeeze(out))
}

/// The public test key for Secure Boot. **No real computer should trust it**: anyone can sign with it.
pub fn test_secure_boot_key() -> SecretKey {
    secure_boot_key(TEST_SEED)
}

/// Another, which the tests' firmware trusts in its place.
pub fn other_secure_boot_key() -> SecretKey {
    secure_boot_key(NEXT_TEST_SEED)
}

/// The test keys' second list: other release keys, and the same root keys.
pub fn next_test_list(list: &KeyList) -> KeyList {
    with_release_keys(list, &SigningKeys::from_seed(Trust::Release, NEXT_TEST_SEED))
}

/// The test root keys' signatures of `new`, the text of a list that is to follow `list`.
pub fn sign_list_with_test_keys(new: &str, list: &KeyList) -> Result<String> {
    sign_list(&SigningKeys::from_seed(Trust::Root, TEST_SEED), new, list)
}

/// Signs `text`, a manifest, with the second pair of test keys.
pub fn sign_with_next_test_keys(text: &[u8], list: &KeyList) -> Result<String> {
    sign_text(&SigningKeys::from_seed(Trust::Release, NEXT_TEST_SEED), text, list)
}

/// The list to follow `list`, with `keys` as its only release keys.
fn with_release_keys(list: &KeyList, keys: &SigningKeys) -> KeyList {
    let mut all = keys.public(Trust::Release).to_vec();
    all.extend(list.keys.iter().filter(|k| k.trust == Trust::Root).cloned());
    KeyList { version: list.version + 1, keys: all }
}

/// Signs a new key list, and checks the result as a program that has the old one will.
fn sign_list(root: &SigningKeys, new: &str, list: &KeyList) -> Result<String> {
    in_list(root, Trust::Root, list)?;
    let signatures = root.sign(new.as_bytes()).ok_or("signing failed")?.to_text();
    list.check_new_list(new.as_bytes(), signatures.as_bytes())
        .map_err(|e| format!("the signatures just made aren't accepted: {e}"))?;
    Ok(signatures)
}

/// Signs `text`, a manifest, with the public test keys.
pub fn sign_with_test_keys(text: &[u8], list: &KeyList) -> Result<String> {
    sign_text(&SigningKeys::from_seed(Trust::Release, TEST_SEED), text, list)
}

/// Signs `text`, a manifest, and checks the result as a loader will.
pub fn sign_text(keys: &SigningKeys, text: &[u8], list: &KeyList) -> Result<String> {
    belongs(keys, list)?;
    let signatures = keys.sign(text).ok_or("signing failed")?.to_text();
    list.check_manifest(text, signatures.as_bytes())
        .map_err(|e| format!("the signatures just made aren't accepted: {e}"))?;
    Ok(signatures)
}

/// Secrets are typed by a person and shown to one: never piped, where they might be kept.
fn at_a_terminal() -> Result {
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        Ok(())
    } else {
        Err("this shows or asks for secrets, so it has to be run by a person, in a terminal of \
             their own"
            .into())
    }
}

/// Writes a file that must not be there yet.
fn write_new(path: &Path, bytes: &[u8]) -> Result {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = fs::File::create_new(path).map_err(fail)?;
    f.write_all(bytes).and_then(|()| f.sync_all()).map_err(fail)
}

fn read_list(path: &Path) -> Result<KeyList> {
    let text = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    KeyList::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn in_list(keys: &SigningKeys, trust: Trust, list: &KeyList) -> Result {
    if keys.public(trust).iter().all(|k| list.keys.contains(k)) {
        Ok(())
    } else {
        Err("these keys aren't the ones in the list".into())
    }
}

fn belongs(keys: &SigningKeys, list: &KeyList) -> Result {
    in_list(keys, Trust::Release, list)
}

fn random(len: usize) -> Result<Secret> {
    let mut out = Secret::zeros(len);
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut out))
        .map_err(|e| format!("random numbers: {e}"))?;
    Ok(out)
}

fn seed_array(seed: &Secret) -> Result<&[u8; 32]> {
    seed[..].try_into().map_err(|_| "a seed is 32 bytes".into())
}

/// Makes a pair of release keys. Answers the locked file, and the keys.
fn new_release_keys(who: &mut impl Person, memory_kib: u32) -> Result<(String, SigningKeys)> {
    // The passphrase: chosen here, since people choose what others guess.
    let numbers = random(2 * PASSPHRASE_WORDS)?;
    let words: Vec<usize> = numbers
        .chunks_exact(2)
        // (2,048 divides 65,536, so every word is equally likely.)
        .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])) % 2048)
        .collect();
    let passphrase = join(&words)?;
    who.say("The release keys' passphrase. Put it in your password manager:\n");
    who.say(&format!("    {}\n", String::from_utf8_lossy(&passphrase)));
    if tidy(&who.ask("Type it (it won't be shown):", true)?) != passphrase {
        return Err("that isn't the passphrase; nothing was made".into());
    }
    let release = random(32)?;
    let locked = lock(&release, &passphrase, &random(16)?, &random(12)?, memory_kib)?;
    // Opened again, as it will be the day it is needed.
    if unlock(&locked, &passphrase)? != release {
        return Err("the locked file doesn't open; nothing was made".into());
    }
    Ok((locked, SigningKeys::from_seed(Trust::Release, seed_array(&release)?)))
}

/// Makes new release keys, to replace those in `old`, which are lost or stolen, and signs the list
/// that says so with the root keys, from their paper. Answers the locked file, the new list and
/// its signatures.
fn replace_release_keys(
    who: &mut impl Person,
    old: &KeyList,
    memory_kib: u32,
) -> Result<(String, String, String)> {
    who.say("This replaces the keys that sign releases. You need the root keys' paper.\n");
    // The paper first: without it there is no use in making anything.
    let root = SigningKeys::from_seed(Trust::Root, seed_array(&ask_root(who)?)?);
    in_list(&root, Trust::Root, old)?;
    let (locked, release) = new_release_keys(who, memory_kib)?;
    let list = with_release_keys(old, &release).to_text();
    let signatures = sign_list(&root, &list, old)?;
    Ok((locked, list, signatures))
}

/// Makes both pairs. Answers the locked file, and the public key list.
fn new_keys(who: &mut impl Person, memory_kib: u32) -> Result<(String, String)> {
    who.say(
        "This makes the keys that sign PrettyBigRock's releases. You need two sheets of paper.\n",
    );
    let (locked, release) = new_release_keys(who, memory_kib)?;

    let root = random(32)?;
    who.say("\nThe root keys, to be kept on paper only, in two safe places. Copy every line:\n");
    for (i, line) in root_lines(seed_array(&root)?)?.iter().enumerate() {
        who.say(&format!("    {}: {}", i + 1, String::from_utf8_lossy(line)));
    }
    who.say("\nNow type them back from the paper.");
    if ask_root(who)? != root {
        return Err("those aren't the words; nothing was made".into());
    }

    let mut keys = release.public(Trust::Release).to_vec();
    keys.extend(SigningKeys::from_seed(Trust::Root, seed_array(&root)?).public(Trust::Root));
    Ok((locked, KeyList { version: 1, keys }.to_text()))
}

// ---- words

fn word(i: usize) -> Result<&'static str> {
    WORDS.lines().nth(i).ok_or_else(|| "the word list is short".into())
}

/// A word's number, by its first four letters, which no two words share.
fn word_number(w: &[u8]) -> Option<usize> {
    let short = |w: &[u8]| -> [u8; 4] {
        core::array::from_fn(|i| w.get(i).map_or(b' ', u8::to_ascii_lowercase))
    };
    (w.len() >= 3).then(|| WORDS.lines().position(|x| short(x.as_bytes()) == short(w)))?
}

/// Words by their numbers, with a space between each two.
fn join(numbers: &[usize]) -> Result<Secret> {
    let mut out = Secret::zeros(9 * numbers.len());
    let mut at = 0;
    for (i, n) in numbers.iter().enumerate() {
        for b in (if i > 0 { " " } else { "" }).bytes().chain(word(*n)?.bytes()) {
            out[at] = b;
            at += 1;
        }
    }
    Ok(Secret::copy_of(&out[..at]))
}

/// A passphrase as typed, in the form it was made: small letters, one space between words.
fn tidy(typed: &[u8]) -> Secret {
    let mut out = Secret::zeros(typed.len());
    let mut at = 0;
    for w in typed.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty()) {
        if at > 0 {
            out[at] = b' ';
            at += 1;
        }
        for b in w {
            out[at] = b.to_ascii_lowercase();
            at += 1;
        }
    }
    Secret::copy_of(&out[..at])
}

/// The word that checks line `line` of the root words. A wrong word on the line passes one time in
/// 2,048, and then the seed's own check byte is left.
fn check_word(line: usize, numbers: &[usize]) -> usize {
    let mut h = Sha256::new();
    h.update(&[line as u8]);
    for n in numbers {
        h.update(&(*n as u16).to_le_bytes());
    }
    let d = h.finish();
    usize::from(u16::from_le_bytes([d[0], d[1]])) % 2048
}

/// A seed as words, as BIP 39 writes 256 bits: they and one byte of their SHA-256 are 264 bits, or
/// 24 words of 11. Each line of six gets a check word, so a slip is found where it is.
fn root_lines(seed: &[u8; 32]) -> Result<Vec<Secret>> {
    let check = Sha256::digest(seed)[0];
    let bit = |i: usize| {
        let byte = if i < 256 { seed[i / 8] } else { check };
        usize::from(byte >> (7 - i % 8) & 1)
    };
    let number = |w: usize| (0..11).fold(0, |n, b| n << 1 | bit(11 * w + b));
    (0..LINES)
        .map(|l| {
            let mut numbers: Vec<usize> =
                (0..ON_A_LINE).map(|w| number(l * ON_A_LINE + w)).collect();
            numbers.push(check_word(l, &numbers));
            join(&numbers)
        })
        .collect()
}

/// One line of the root words as typed: its six numbers, or what is wrong with it.
fn read_line(line: usize, typed: &[u8]) -> Result<Vec<usize>> {
    let words: Vec<&[u8]> =
        typed.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty()).collect();
    if words.len() != ON_A_LINE + 1 {
        return Err(format!("a line has {} words, not {}", ON_A_LINE + 1, words.len()));
    }
    let mut numbers = Vec::new();
    for (i, w) in words.iter().enumerate() {
        numbers.push(word_number(w).ok_or(format!("word {} isn't in the list", i + 1))?);
    }
    if numbers.pop() != Some(check_word(line, &numbers)) {
        return Err("a word on that line is wrong, or two are the wrong way round".into());
    }
    Ok(numbers)
}

/// Asks for the root words, a line at a time, each as often as it takes.
fn ask_root(who: &mut impl Person) -> Result<Secret> {
    let mut seed = Secret::zeros(33);
    for line in 0..LINES {
        let numbers = loop {
            let typed = who.ask(&format!("Line {}:", line + 1), true)?;
            match read_line(line, &typed) {
                Ok(n) => break n,
                Err(e) => who.say(&format!("{e}; again, please")),
            }
        };
        for (w, n) in numbers.iter().enumerate() {
            for b in 0..11 {
                let at = 11 * (line * ON_A_LINE + w) + b;
                seed[at / 8] |= ((n >> (10 - b) & 1) as u8) << (7 - at % 8);
            }
        }
    }
    if Sha256::digest(&seed[..32])[0] != seed[32] {
        return Err("each line is right, but not together: are they in order?".into());
    }
    Ok(Secret::copy_of(&seed[..32]))
}

// ---- the locked file

const HEADER: [&str; 2] = ["pbr-locked-keys", "1"];

/// Locks `seed` with `passphrase`: a text of three lines, saying how it was done, so that the
/// settings can be raised one day without a new format.
fn lock(seed: &[u8], passphrase: &[u8], salt: &[u8], nonce: &[u8], memory: u32) -> Result<String> {
    let mut head = format!("{} {}\nargon2id {memory} {PASSES} {LANES} ", HEADER[0], HEADER[1]);
    put_base64(&mut head, salt);
    head.push('\n');
    let key = stretch(passphrase, salt, memory, PASSES, LANES)?;
    let nonce_array: &[u8; 12] = nonce.try_into().map_err(|_| "a nonce is 12 bytes")?;
    let mut sealed = Secret::copy_of(seed);
    // The lines above are sealed with it: changing the settings changes the tag.
    let tag = aead::seal(seed_array(&key)?, nonce_array, head.as_bytes(), &mut sealed);
    let mut out = head;
    out.push_str("chacha20-poly1305 ");
    put_base64(&mut out, nonce);
    out.push(' ');
    put_base64(&mut out, &[&sealed[..], &tag[..]].concat());
    out.push('\n');
    Ok(out)
}

/// The key a passphrase gives, slowly.
fn stretch(phrase: &[u8], salt: &[u8], memory: u32, passes: u32, lanes: u32) -> Result<Secret> {
    let mut key = Secret::zeros(32);
    let params = Params { passes, memory_kib: memory, lanes, salt, secret: &[], associated: &[] };
    argon2::argon2id(phrase, &params, &mut key).ok_or("the lock's settings aren't allowed")?;
    Ok(key)
}

/// Opens a locked file's text with `passphrase`.
fn unlock(text: &str, passphrase: &[u8]) -> Result<Secret> {
    let bad = || "it isn't a locked key file".to_string();
    let mut lines = Lines::new(text.as_bytes(), 4096).map_err(|_| bad())?;
    let mut read = || -> Option<_> {
        (lines.fields::<2>().ok()?? == HEADER).then_some(())?;
        let [kind, memory, passes, lanes, salt] = lines.fields().ok()??;
        let [cipher, nonce, sealed] = lines.fields().ok()??;
        (kind == "argon2id" && cipher == "chacha20-poly1305").then_some(())?;
        lines.fields::<1>().ok()?.is_none().then_some(())?;
        let setting = |s, most| number(s).filter(|n| *n <= most).map(|n| n as u32);
        // (More memory or time than this is a broken file, not a careful one.)
        let settings = (setting(memory, 8 << 20)?, setting(passes, 64)?, setting(lanes, 64)?);
        Some((settings, base64(salt)?, base64(nonce)?, base64(sealed)?))
    };
    let ((memory, passes, lanes), salt, nonce, sealed) = read().ok_or_else(bad)?;
    let nonce: [u8; 12] = nonce.try_into().map_err(|_| bad())?;
    let (data, tag) = sealed.split_last_chunk::<16>().ok_or_else(bad)?;
    let head = text.rfind("chacha20-poly1305").map(|at| &text[..at]).ok_or_else(bad)?;
    let key = stretch(passphrase, &salt, memory, passes, lanes)?;
    let mut seed = Secret::copy_of(data);
    if !aead::open(seed_array(&key)?, &nonce, head.as_bytes(), &mut seed, tag) {
        return Err("it doesn't open: the passphrase is wrong, or the file is damaged".into());
    }
    Ok(seed)
}

fn unlock_file(who: &mut impl Person, path: &Path) -> Result<SigningKeys> {
    let seed = unlock_seed(who, path)?;
    Ok(SigningKeys::from_seed(Trust::Release, seed_array(&seed)?))
}

/// Everything that signs a release (`release.rs`), from the locked file at `path`, whose keys must be
/// the ones in `list`.
pub fn unlock_signer(path: &Path, list: &KeyList) -> Result<Signer> {
    at_a_terminal()?;
    let seed = unlock_seed(&mut Terminal, path)?;
    let signer = signer(seed_array(&seed)?);
    belongs(&signer.keys, list)?;
    Ok(signer)
}

/// What signs a release, from the release seed.
pub fn signer(seed: &[u8; 32]) -> Signer {
    Signer {
        keys: SigningKeys::from_seed(Trust::Release, seed),
        secure_boot: secure_boot_key(seed),
        secure_boot_name: SECURE_BOOT_NAME,
    }
}

/// What signs a trial of Secure Boot (`release::trial`): the public test keys for the system, and for
/// the loaders a new key that is written nowhere.
pub fn trial_signer() -> Result<Signer> {
    let seed = random(32)?;
    Ok(Signer { secure_boot: secure_boot_key(seed_array(&seed)?), ..signer(TEST_SEED) })
}

fn unlock_seed(who: &mut impl Person, path: &Path) -> Result<Secret> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let passphrase = tidy(&who.ask("The release keys' passphrase:", true)?);
    who.say("Unlocking, which is slow on purpose...");
    unlock(&text, &passphrase).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Someone who copies what they are shown onto paper, and types it back.
    #[derive(Default)]
    struct Copier {
        shown: Vec<String>,
        /// How many times a line is typed wrong first.
        slips: usize,
        asked: Vec<bool>,
    }

    impl Person for Copier {
        fn say(&mut self, text: &str) {
            self.shown.push(text.to_string());
        }
        fn ask(&mut self, question: &str, hidden: bool) -> Result<Secret> {
            self.asked.push(hidden);
            let start = match question.strip_prefix("Line ") {
                Some(n) => format!("    {}: ", &n[..1]),
                None => "    ".into(),
            };
            // (The passphrase has no number before it, as the root words' lines have.)
            let mut lines = self.shown.iter().filter_map(|s| s.strip_prefix(&start));
            let line = lines.find(|l| !l.contains(':')).expect("shown");
            if question.starts_with("Line ") && self.slips > 0 {
                self.slips -= 1;
                // Two words the wrong way round.
                let mut w: Vec<&str> = line.split_whitespace().collect();
                w.swap(1, 2);
                return Ok(Secret::copy_of(w.join(" ").as_bytes()));
            }
            // As people type: capitals, and spaces where they like.
            Ok(Secret::copy_of(format!(" {}  ", line.trim().to_uppercase()).as_bytes()))
        }
    }

    const WORDS_SHA256: &str = "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda";

    #[test]
    fn the_word_list_is_the_one_we_mean() {
        let hash: String =
            Sha256::digest(WORDS.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hash, WORDS_SHA256);
        assert_eq!(WORDS.lines().count(), 2048);
        for (i, w) in WORDS.lines().enumerate() {
            assert_eq!(word_number(w.as_bytes()), Some(i), "{w}");
        }
        assert_eq!(word_number(b"zzzz"), None);
        assert_eq!(word_number(b"ab"), None);
        // (`act` and `actor`: a word of three letters isn't the start of another.)
        assert_ne!(word_number(b"act"), word_number(b"actor"));
    }

    /// BIP 39's own examples for 256 bits.
    #[test]
    fn a_seed_is_written_as_bip_39_writes_it() {
        let words = |seed: [u8; 32]| -> Vec<String> {
            let lines = root_lines(&seed).unwrap();
            let line = |l: &Secret| String::from_utf8(l.to_vec()).unwrap();
            // Without each line's check word.
            lines
                .iter()
                .map(line)
                .flat_map(|l| l.split(' ').take(6).map(String::from).collect::<Vec<_>>())
                .collect()
        };
        let mut zeros = vec!["abandon"; 23];
        zeros.push("art");
        assert_eq!(words([0; 32]), zeros);
        let mut ones = vec!["zoo"; 23];
        ones.push("vote");
        assert_eq!(words([0xff; 32]), ones);
    }

    #[test]
    fn slips_in_the_root_words_are_found_on_their_line() {
        let seed: [u8; 32] = core::array::from_fn(|i| (i * 37 + 5) as u8);
        for (l, line) in root_lines(&seed).unwrap().iter().enumerate() {
            let line = String::from_utf8(line.to_vec()).unwrap();
            let words: Vec<&str> = line.split(' ').collect();
            assert!(read_line(l, line.as_bytes()).is_ok());
            // The first four letters are enough.
            let short: Vec<&str> = words.iter().map(|w| &w[..w.len().min(4)]).collect();
            assert!(read_line(l, short.join(" ").as_bytes()).is_ok());
            assert!(read_line((l + 1) % LINES, line.as_bytes()).is_err(), "another line's place");
            assert!(read_line(l, words[..6].join(" ").as_bytes()).is_err(), "one missing");
            for i in 0..6 {
                let mut w = words.clone();
                w.swap(i, i + 1);
                assert!(w == words || read_line(l, w.join(" ").as_bytes()).is_err());
            }
        }
    }

    #[test]
    fn a_locked_file_opens_with_its_passphrase_only() {
        let seed = [9u8; 32];
        let text = lock(&seed, b"seven words", &[1; 16], &[2; 12], 64).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert_eq!(&unlock(&text, b"seven words").unwrap()[..], &seed[..]);
        assert!(unlock(&text, b"seven word").unwrap_err().contains("passphrase"));
        // Any change to it: the settings are sealed too.
        for (i, _) in text.char_indices() {
            let mut t = text.clone().into_bytes();
            t[i] = if t[i] == b'1' { b'2' } else { b'1' };
            let t = String::from_utf8(t).unwrap();
            assert!(t == text || unlock(&t, b"seven words").is_err(), "byte {i}");
        }
        for bad in ["", "pbr-locked-keys 1\n", &text[..text.len() - 1], &(text.clone() + "x\n")] {
            assert!(unlock(bad, b"seven words").is_err());
        }
    }

    fn test_list() -> KeyList {
        KeyList::parse(pbr_release::TRUSTED).unwrap()
    }

    #[test]
    fn files_that_cannot_be_made_are_found_out_first() {
        let folder = std::env::temp_dir().join(format!("pbr-keys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        // As the first time, when there is no `keys/release` yet.
        let (file, list) = (folder.join("locked"), folder.join("keys/release/keys.txt"));
        assert_eq!(can_be_made(&[&file, &list]), Ok(()));
        assert!(!file.exists() && !list.exists());
        write_new(&list, b"a list").unwrap();
        assert!(can_be_made(&[&file, &list]).unwrap_err().contains("already there"));
        // A folder that can't be: there is a file of that name.
        let inside = list.join("more");
        assert!(can_be_made(&[&file, &inside]).unwrap_err().contains("nothing was made"));
        fs::remove_dir_all(&folder).unwrap();
    }

    /// `keys/test/keys.txt` is what [`TEST_SEED`] gives. (`PBR_UPDATE_TEST_KEYS=1` writes it.)
    #[test]
    fn the_test_keys_are_the_ones_in_the_repository() {
        let pair = |trust| SigningKeys::from_seed(trust, TEST_SEED).public(trust);
        let keys = [pair(Trust::Release), pair(Trust::Root)].concat();
        let text = KeyList { version: 1, keys }.to_text();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../keys/test/keys.txt");
        if std::env::var_os("PBR_UPDATE_TEST_KEYS").is_some() {
            fs::write(&path, &text).unwrap();
        }
        assert_eq!(fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn new_keys_sign_what_their_list_accepts() {
        let mut who = Copier { slips: 2, ..Copier::default() };
        let (locked, list) = new_keys(&mut who, 64).unwrap();
        assert!(who.shown.iter().any(|s| s.contains("wrong way round")), "a slip was found");
        assert!(who.asked.iter().all(|hidden| *hidden), "nothing typed is shown");
        // What the person was shown is in neither file.
        for line in who.shown.iter().filter_map(|s| s.strip_prefix("    ")) {
            assert!(!locked.contains(line.trim()) && !list.contains(line.trim()));
        }
        let list = KeyList::parse(list.as_bytes()).unwrap();
        let passphrase = tidy(&who.ask("The passphrase", true).unwrap());
        let seed = unlock(&locked, &passphrase).unwrap();
        let keys = SigningKeys::from_seed(Trust::Release, seed_array(&seed).unwrap());
        let manifest = Manifest {
            version: "2.0.0-beta.1".into(),
            security: 1,
            date: "2026-12-25".into(),
            keys: 1,
            files: vec![pbr_release::FileEntry::of("a", b"b")],
        };
        let text = manifest.to_text().unwrap();
        let sig = sign_text(&keys, text.as_bytes(), &list).unwrap();
        assert_eq!(list.check_manifest(text.as_bytes(), sig.as_bytes()), Ok(manifest));
        // The root keys don't sign releases, nor do anyone else's.
        let other = SigningKeys::from_seed(Trust::Release, &[1; 32]);
        assert!(sign_text(&other, text.as_bytes(), &list).is_err());

        // The release keys are stolen, and replaced with the root words from the paper.
        let mut again = Copier::default();
        again.shown.extend(who.shown.iter().filter(|s| s.contains(": ")).cloned());
        let (locked, new, by) = replace_release_keys(&mut again, &list, 64).unwrap();
        assert!(again.asked.iter().all(|hidden| *hidden), "nothing typed is shown");
        let new = list.check_new_list(new.as_bytes(), by.as_bytes()).unwrap();
        assert_eq!(new.version, 2);
        assert!(new.keys.iter().all(|k| k.trust == Trust::Root || !list.keys.contains(k)));
        assert!(belongs(&keys, &new).is_err(), "the stolen keys are out");
        let passphrase = again.shown.iter().find(|s| s.starts_with("    ") && !s.contains(':'));
        let seed = unlock(&locked, &tidy(passphrase.unwrap().as_bytes())).unwrap();
        belongs(&SigningKeys::from_seed(Trust::Release, seed_array(&seed).unwrap()), &new).unwrap();
        // Nobody else's paper will do.
        assert!(replace_release_keys(&mut again, &next_test_list(&test_list()), 64).is_err());
    }
}
