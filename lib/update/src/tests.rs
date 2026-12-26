// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

use super::*;
use pbr_release::{FileEntry, SigningKeys, Trust};
use pbr_slots::bios::InUse;
use std::collections::BTreeMap;
use std::sync::LazyLock;

/// A system: its files by path.
type Files = Vec<(String, Vec<u8>)>;

fn system(seed: u8) -> Files {
    let data = |n: usize| (0..n).map(|i| (i / 3) as u8 ^ seed).collect::<Vec<u8>>();
    vec![
        ("loader/bios.bin".into(), data(SECTOR * (3 + usize::from(seed)))),
        ("loader/BOOTAA64.EFI".into(), data(3000)),
        ("loader/BOOTX64.EFI".into(), data(2000 + usize::from(seed))),
        ("x86_64/kernel.elf".into(), data(150_000)),
        ("x86_64/startup.arc".into(), data(65536)),
        ("x86_64/ucode/06-2a-07".into(), data(10)),
    ]
}

/// A system signed: its update file, and the key list it is good by. (An SLH-DSA signature takes
/// a while, so the tests share these.)
struct Signed {
    files: Files,
    text: Vec<u8>,
    signatures: Vec<u8>,
    /// The key list it brings, and its signatures.
    keys: Option<(Vec<u8>, Vec<u8>)>,
}

fn sign(seed: u8, security: u32) -> Signed {
    signed_by(1, seed, security)
}

fn signed_by(key: u8, seed: u8, security: u32) -> Signed {
    let files = system(seed);
    let manifest = Manifest {
        version: format!("2.0.{seed}"),
        security,
        date: "2026-12-26".into(),
        keys: 1,
        files: files.iter().map(|(p, d)| FileEntry::of(p, d)).collect(),
    };
    let text = manifest.to_text().unwrap().into_bytes();
    let keys = SigningKeys::from_seed(Trust::Release, &[key; 32]);
    let signatures = keys.sign(&text).unwrap().to_text().into_bytes();
    Signed { files, text, signatures, keys: None }
}

/// The system [`NEW`] is, signed with other release keys, and with a list that names them instead of
/// the old, signed by the root keys.
static REKEYED: LazyLock<Signed> = LazyLock::new(|| {
    let mut s = signed_by(2, 2, 5);
    let list = NEW_LIST.to_text().into_bytes();
    let by = SigningKeys::from_seed(Trust::Root, &[1; 32]).sign(&list).unwrap();
    s.keys = Some((list, by.to_text().into_bytes()));
    s
});
static NEW_LIST: LazyLock<KeyList> = LazyLock::new(|| {
    let mut list = KEYS.clone();
    list.version = 2;
    let keys = SigningKeys::from_seed(Trust::Release, &[2; 32]).public(Trust::Release);
    list.keys.splice(0..2, keys);
    list
});

static OLD: LazyLock<Signed> = LazyLock::new(|| sign(1, 5));
static NEW: LazyLock<Signed> = LazyLock::new(|| sign(2, 5));
static KEYS: LazyLock<KeyList> = LazyLock::new(|| KeyList {
    version: 1,
    keys: [Trust::Release, Trust::Root]
        .map(|t| SigningKeys::from_seed(t, &[1; 32]).public(t))
        .concat(),
});

impl Signed {
    fn file(&self) -> Vec<u8> {
        let mut all: Vec<(&str, &[u8])> =
            vec![("manifest", &self.text), ("manifest.sig", &self.signatures)];
        if let Some((list, by)) = &self.keys {
            all.extend([("keys", &list[..]), ("keys.sig", &by[..])]);
        }
        all.extend(self.files.iter().map(|(p, d)| (p.as_str(), d.as_slice())));
        pbr_archive::build(&all).unwrap()
    }
}

impl Source for Vec<u8> {
    fn size(&self) -> u64 {
        self.len() as u64
    }
    fn read(&mut self, at: u64, buf: &mut [u8]) -> Result<(), Failed> {
        let at = at as usize;
        buf.copy_from_slice(self.get(at..at + buf.len()).ok_or(Failed)?);
        Ok(())
    }
}

/// A boot disk that loses its power at a chosen write, which it does half of.
#[derive(Clone)]
struct Pretend {
    state: [[u8; SECTOR]; COPIES],
    files: BTreeMap<(&'static str, String), Vec<u8>>,
    writing: Option<(&'static str, String)>,
    /// The writes left before the power goes.
    left: usize,
    writes: usize,
    room: u64,
    /// A file whose contents go wrong on the disk without it saying so.
    spoils: Option<&'static str>,
    /// The UEFI loaders in place, the BIOS loader's two places, and which is in use.
    uefi: BTreeMap<String, Vec<u8>>,
    places: [Vec<u8>; 2],
    bios: Option<InUse>,
}

/// What a system calls the loader `name`.
fn loader(system: &Signed, name: &str) -> Vec<u8> {
    let path = format!("loader/{name}");
    system.files.iter().find(|(p, _)| *p == path).unwrap().1.clone()
}

impl Pretend {
    /// A disk with the old system in `slot`, in use.
    fn new(slot: Slot) -> Pretend {
        let mut d = Pretend {
            state: [[0; SECTOR]; COPIES],
            files: BTreeMap::new(),
            writing: None,
            left: usize::MAX,
            writes: 0,
            room: 1 << 30,
            spoils: None,
            uefi: ["BOOTX64.EFI", "BOOTAA64.EFI"]
                .map(|n| (n.to_string(), loader(&OLD, n)))
                .into_iter()
                .collect(),
            places: [loader(&OLD, "bios.bin"), Vec::new()],
            bios: Some(InUse { place: 0, sectors: 4 }),
        };
        let new = State::new();
        for s in [new, new.good(slot).unwrap_or(new)] {
            let (copy, sector) = s.to_write();
            d.state[copy] = sector;
        }
        d.put(slot, &OLD);
        d
    }

    fn put(&mut self, slot: Slot, system: &Signed) {
        for (p, data) in &system.files {
            self.files.insert((slot.name(), p.clone()), data.clone());
        }
        self.files.insert((slot.name(), "manifest".into()), system.text.clone());
        self.files.insert((slot.name(), "manifest.sig".into()), system.signatures.clone());
    }

    /// Whether this write happens whole. If not, the power is off from now on.
    fn power(&mut self) -> bool {
        self.writes += 1;
        self.left = self.left.saturating_sub(1);
        self.left > 0
    }

    fn check_power(&self) -> Result<(), Failed> {
        if self.left > 0 { Ok(()) } else { Err(Failed) }
    }

    /// Whether `slot` holds just `system`, whole: the loader's check, without the arithmetic.
    fn holds(&self, slot: Slot, system: &Signed) -> bool {
        let file = |p: &str| self.files.get(&(slot.name(), p.to_string()));
        file("manifest") == Some(&system.text)
            && file("manifest.sig") == Some(&system.signatures)
            && system.files.iter().all(|(p, d)| file(p) == Some(d))
    }

    /// Turns the machine on, and does what the loaders do (`boot/common`). Answers the slot started
    /// and the seed of the system in it.
    fn start(&mut self) -> Option<(Slot, u8)> {
        self.left = usize::MAX;
        let state = State::read(&self.state)?;
        let start = state.start();
        if let Some(used) = start.write_first {
            let (copy, sector) = used.to_write();
            self.state[copy] = sector;
        }
        [start.slot, start.slot.other()].into_iter().find_map(|slot| {
            let seed = [(&*OLD, 1), (&*NEW, 2)].into_iter().find(|(s, _)| self.holds(slot, s))?.1;
            Some((slot, seed))
        })
    }
}

impl Disk for Pretend {
    fn state(&mut self) -> Result<[[u8; SECTOR]; COPIES], Failed> {
        self.check_power()?;
        Ok(self.state)
    }
    fn write_state(&mut self, copy: usize, sector: &[u8; SECTOR]) -> Result<(), Failed> {
        self.check_power()?;
        let whole = self.power();
        let n = if whole { SECTOR } else { SECTOR / 2 };
        self.state[copy] = [0xEE; SECTOR];
        self.state[copy][..n].copy_from_slice(&sector[..n]);
        if whole { Ok(()) } else { Err(Failed) }
    }
    fn room(&mut self, _slot: Slot) -> Result<u64, Failed> {
        Ok(self.room)
    }
    fn empty(&mut self, slot: Slot) -> Result<(), Failed> {
        let names: Vec<_> = self.files.keys().filter(|k| k.0 == slot.name()).cloned().collect();
        for n in names {
            self.check_power()?;
            if self.power() {
                self.files.remove(&n);
            }
        }
        self.check_power()
    }
    fn create(&mut self, slot: Slot, path: &str) -> Result<(), Failed> {
        self.check_power()?;
        let name = (slot.name(), path.to_string());
        if self.power() {
            self.files.insert(name.clone(), Vec::new());
            self.writing = Some(name);
        }
        self.check_power()
    }
    fn write(&mut self, data: &[u8]) -> Result<(), Failed> {
        self.check_power()?;
        let n = if self.power() { data.len() } else { data.len() / 2 };
        let name = self.writing.clone().unwrap();
        let mut data = data[..n].to_vec();
        if self.spoils == Some(name.1.as_str()) {
            data[0] ^= 1;
        }
        self.files.get_mut(&name).unwrap().extend(data);
        self.check_power()
    }
    fn finish(&mut self) -> Result<(), Failed> {
        self.check_power()?;
        self.writing = None;
        Ok(())
    }
    fn size(&mut self, slot: Slot, path: &str) -> Result<u64, Failed> {
        self.check_power()?;
        self.files.get(&(slot.name(), path.into())).map(|f| f.len() as u64).ok_or(Failed)
    }
    fn read(&mut self, slot: Slot, path: &str, at: u64, buf: &mut [u8]) -> Result<(), Failed> {
        self.check_power()?;
        self.files.get_mut(&(slot.name(), path.into())).ok_or(Failed)?.read(at, buf)
    }
}

fn update(disk: &mut Pretend, running: Slot) -> Result<(), Problem> {
    let mut file = NEW.file();
    let update = Update::open(&mut file, &KEYS)?;
    install(&update, &mut file, disk, running, 5, "x86_64")
}

#[test]
fn an_update_is_tried_and_kept() {
    for slot in [Slot::A, Slot::B] {
        let mut d = Pretend::new(slot);
        assert_eq!(update(&mut d, slot), Ok(()));
        assert!(d.holds(slot, &OLD) && d.holds(slot.other(), &NEW));
        let there = installed(&mut d, slot.other(), &KEYS).unwrap();
        assert_eq!(there.version, "2.0.2");
        assert_eq!(d.start(), Some((slot.other(), 2)));
        // While it is on its try, nothing may be written over the system to fall back on.
        assert_eq!(update(&mut d, slot.other()), Err(Problem::NotYet));
        assert_eq!(good(&mut d, slot.other()), Ok(true));
        assert_eq!(good(&mut d, slot.other()), Ok(false));
        for _ in 0..3 {
            assert_eq!(d.start(), Some((slot.other(), 2)));
        }
        assert_eq!(update(&mut d, slot.other()), Ok(()));
    }
}

#[test]
fn an_update_that_never_comes_to_a_good_start_is_left() {
    let mut d = Pretend::new(Slot::A);
    update(&mut d, Slot::A).unwrap();
    assert_eq!(d.start(), Some((Slot::B, 2)));
    assert_eq!(d.start(), Some((Slot::A, 1)));
    assert_eq!(good(&mut d, Slot::A), Ok(false));
    assert_eq!(d.start(), Some((Slot::A, 1)));
    // And it can be tried again by installing it again.
    update(&mut d, Slot::A).unwrap();
    assert_eq!(d.start(), Some((Slot::B, 2)));
}

/// The power goes at every write in turn: from a disk with nothing in the other slot, one with a
/// system there, and one where an update waits to be tried. The machine always starts, and starts
/// the new system only if it was installed whole.
#[test]
fn the_power_may_go_at_any_write() {
    let mut file = NEW.file();
    let up = Update::open(&mut file, &KEYS).unwrap();
    let mut other = Pretend::new(Slot::A);
    other.put(Slot::B, &OLD);
    let mut waiting = Pretend::new(Slot::A);
    install(&up, &mut file, &mut waiting, Slot::A, 5, "x86_64").unwrap();
    for (case, before) in [Pretend::new(Slot::A), other, waiting].into_iter().enumerate() {
        let mut whole = before.clone();
        whole.writes = 0;
        install(&up, &mut file, &mut whole, Slot::A, 5, "x86_64").unwrap();
        assert!(whole.writes > 10);
        for left in 1..=whole.writes {
            let mut d = before.clone();
            d.left = left;
            assert!(install(&up, &mut file, &mut d, Slot::A, 5, "x86_64").is_err());
            assert!(d.holds(Slot::A, &OLD), "case {case}, write {left}: the system in use");
            if (case, left) == (2, 1) {
                // The update that waited is still there and whole, and the first write, which says
                // that it doesn't wait any more, wasn't done: so it is tried.
                assert_eq!(d.start(), Some((Slot::B, 2)));
                continue;
            }
            assert_eq!(d.start(), Some((Slot::A, 1)), "case {case}, write {left}");
            // The update can be installed afterwards as if nothing had happened.
            assert_eq!(install(&up, &mut file, &mut d, Slot::A, 5, "x86_64"), Ok(()));
            assert_eq!(d.start(), Some((Slot::B, 2)), "case {case}, write {left}, again");
        }
    }
}

/// The power goes while a good start is written down: the new system is kept, or the old one is
/// back, and either way the machine starts.
#[test]
fn the_power_may_go_while_a_good_start_is_written() {
    let mut d = Pretend::new(Slot::A);
    update(&mut d, Slot::A).unwrap();
    d.start().unwrap();
    d.left = 1;
    assert_eq!(good(&mut d, Slot::B), Err(Problem::Disk));
    assert_eq!(d.start(), Some((Slot::A, 1)));
}

#[test]
fn what_isnt_right_is_refused_before_anything_is_written() {
    let good_file = NEW.file();
    let open = |f: &[u8]| Update::open(&mut f.to_vec(), &KEYS).map(|_| ());
    assert_eq!(open(&good_file), Ok(()));
    // Not an update at all, or cut short in its list or in its files.
    for f in [&b""[..], b"PBRARCHV", &[0; 4096], &good_file[..100], &good_file[..9000]] {
        assert_eq!(open(f), Err(Problem::NotAnUpdate));
    }
    // The manifest changed.
    let mut f = good_file.clone();
    let at = f.windows(8).position(|w| w == b"security").unwrap();
    f[at + 9] = b'9';
    assert!(matches!(open(&f), Err(Problem::NotTrusted(_))));
    // Signed, but by nobody we know.
    let mut strangers = KEYS.clone();
    let theirs = SigningKeys::from_seed(Trust::Release, &[9; 32]).public(Trust::Release);
    strangers.keys.splice(0..2, theirs);
    assert!(matches!(
        Update::open(&mut good_file.clone(), &strangers),
        Err(Problem::NotTrusted(_))
    ));
    // Good, but not for this machine.
    let mut file = good_file;
    let up = Update::open(&mut file, &KEYS).unwrap();
    let mut d = Pretend::new(Slot::A);
    let mut go = |security, arch| install(&up, &mut file, &mut d, Slot::A, security, arch);
    assert_eq!(go(6, "x86_64"), Err(Problem::TooOld));
    assert_eq!(go(5, "aarch64"), Err(Problem::WrongComputer));
    d.room = 200_000;
    assert_eq!(install(&up, &mut file, &mut d, Slot::A, 5, "x86_64"), Err(Problem::NoRoom));
    assert_eq!(d.writes, 0);
}

/// The list of files is read before any signature is checked, so nothing in it may do harm.
#[test]
fn any_byte_of_the_list_may_be_wrong() {
    let good = NEW.file();
    let table = pbr_archive::HEADER * 6;
    for at in 0..table {
        for to in [0, 0x7F, 0xFF] {
            let mut f = good.clone();
            f[at] = to;
            if let Ok(found) = index(&mut f) {
                assert!(found.iter().all(|e| e.1 + e.2 <= f.len() as u64));
            }
        }
    }
}

/// A file that is changed while it is installed, or a disk that spoils what it is given, is found
/// out by reading back, and the update isn't tried.
#[test]
fn what_is_read_back_decides() {
    let mut file = NEW.file();
    let up = Update::open(&mut file, &KEYS).unwrap();
    let at = up.starts[0] as usize;
    let mut changed = file.clone();
    changed[at + 70_000] ^= 1;
    let mut d = Pretend::new(Slot::A);
    let r = install(&up, &mut changed, &mut d, Slot::A, 5, "x86_64");
    assert_eq!(r, Err(Problem::Damaged));
    assert_eq!(d.start(), Some((Slot::A, 1)));
    for spoils in ["manifest", "manifest.sig", "x86_64/ucode/06-2a-07"] {
        let mut d = Pretend::new(Slot::A);
        d.spoils = Some(spoils);
        let r = install(&up, &mut file, &mut d, Slot::A, 5, "x86_64");
        assert_eq!(r, Err(Problem::Damaged), "{spoils}");
        assert_eq!(d.start(), Some((Slot::A, 1)));
    }
}

/// With both copies of the boot state damaged, the slot running is taken to be the one in use.
#[test]
fn a_lost_state_is_made_again() {
    for slot in [Slot::A, Slot::B] {
        let mut d = Pretend::new(slot);
        d.state = [[0xAA; SECTOR]; COPIES];
        assert_eq!(update(&mut d, slot), Ok(()));
        assert!(d.holds(slot, &OLD));
        assert_eq!(d.start(), Some((slot.other(), 2)));
        assert_eq!(d.start(), Some((slot, 1)));
        d.state = [[0xAA; SECTOR]; COPIES];
        assert_eq!(good(&mut d, slot), Ok(false));
        assert_eq!(State::read(&d.state).unwrap().in_use, slot);
    }
}

impl Loaders for Pretend {
    fn uefi(&mut self, name: &str) -> Result<Option<Vec<u8>>, Failed> {
        self.check_power()?;
        Ok(self.uefi.get(name).cloned())
    }
    fn replace_uefi(&mut self, name: &str, data: &[u8]) -> Result<(), Failed> {
        self.check_power()?;
        // (All or nothing: `lib/fat`'s own tests see to that.)
        if self.power() {
            self.uefi.insert(name.into(), data.into());
        }
        self.check_power()
    }
    fn bios_in_use(&mut self) -> Result<Option<InUse>, Failed> {
        self.check_power()?;
        Ok(self.bios)
    }
    fn read_bios(&mut self, at: InUse) -> Result<Vec<u8>, Failed> {
        self.check_power()?;
        let place = &self.places[at.place as usize];
        Ok(place.get(..at.sectors as usize * SECTOR).ok_or(Failed)?.to_vec())
    }
    fn write_bios(&mut self, place: u32, data: &[u8]) -> Result<(), Failed> {
        assert_ne!(Some(place), self.bios.map(|b| b.place), "the loader in use was written over");
        let there = &mut self.places[place as usize];
        there.resize(there.len().max(data.len()), 0);
        for (i, piece) in data.chunks(SECTOR).enumerate() {
            self.check_power()?;
            let n = if self.power() { SECTOR } else { SECTOR / 2 };
            let there = &mut self.places[place as usize][i * SECTOR..];
            there[..n].copy_from_slice(&piece[..n]);
            if self.spoils == Some("bios") {
                there[7] ^= 1;
            }
        }
        self.check_power()
    }
    fn use_bios(&mut self, new: InUse) -> Result<(), Failed> {
        self.check_power()?;
        if self.power() {
            self.bios = Some(new);
        }
        self.check_power()
    }
}

impl Pretend {
    /// Whose loaders are in place: the seed of the old system or the new for each, which must be
    /// whole.
    fn loaders(&self) -> [u8; 3] {
        let whose = |name: &str, now: &[u8]| {
            let of = [(&*OLD, 1), (&*NEW, 2)].into_iter().find(|(s, _)| loader(s, name) == now);
            of.unwrap_or_else(|| panic!("{name} isn't whole")).1
        };
        let b = self.bios.unwrap();
        let stage = &self.places[b.place as usize][..b.sectors as usize * SECTOR];
        let uefi = |name: &str| whose(name, &self.uefi[name]);
        [uefi("BOOTX64.EFI"), uefi("BOOTAA64.EFI"), whose("bios.bin", stage)]
    }
}

#[test]
fn loaders_are_replaced_only_after_a_good_start() {
    let mut d = Pretend::new(Slot::A);
    // The system in use has the loaders that are there: nothing to do, and nothing written.
    let before = d.writes;
    assert_eq!(replace_loaders(&mut d, Slot::A, &KEYS), Ok(vec![]));
    assert_eq!(d.writes, before);
    update(&mut d, Slot::A).unwrap();
    assert_eq!(d.start(), Some((Slot::B, 2)));
    // On its one try it may not.
    assert_eq!(replace_loaders(&mut d, Slot::B, &KEYS), Err(Problem::NotYet));
    assert_eq!(d.loaders(), [1, 1, 1]);
    assert_eq!(good(&mut d, Slot::B), Ok(true));
    let done = replace_loaders(&mut d, Slot::B, &KEYS).unwrap();
    assert_eq!(done, ["BOOTX64.EFI", "BOOTAA64.EFI", "the BIOS loader"]);
    assert_eq!(d.loaders(), [2, 2, 2]);
    assert_eq!(d.bios.unwrap().place, 1);
    assert_eq!(replace_loaders(&mut d, Slot::B, &KEYS), Ok(vec![]));
}

#[test]
fn whenever_the_power_goes_every_loader_is_whole() {
    let mut ready = Pretend::new(Slot::A);
    update(&mut ready, Slot::A).unwrap();
    ready.start();
    good(&mut ready, Slot::B).unwrap();
    // The place not in use may hold something already, from an update before.
    for left_over in [Vec::new(), vec![0x55; SECTOR * 20]] {
        ready.places[1] = left_over;
        ready.writes = 0;
        let mut all = ready.clone();
        replace_loaders(&mut all, Slot::B, &KEYS).unwrap();
        for cut in 1..=all.writes {
            let mut d = ready.clone();
            d.left = cut;
            assert!(replace_loaders(&mut d, Slot::B, &KEYS).is_err(), "cut at write {cut}");
            // (This checks that each is whole.)
            d.loaders();
            // At the next good start it is done.
            assert_eq!(d.start(), Some((Slot::B, 2)));
            replace_loaders(&mut d, Slot::B, &KEYS).unwrap();
            assert_eq!(d.loaders(), [2, 2, 2], "cut at write {cut}");
        }
    }
}

#[test]
fn a_loader_that_goes_wrong_is_never_used() {
    let mut d = Pretend::new(Slot::A);
    update(&mut d, Slot::A).unwrap();
    d.start();
    good(&mut d, Slot::B).unwrap();
    // What was written to the BIOS loader's place doesn't read back the same: the UEFI loaders are
    // still replaced, and the old BIOS loader stays.
    let mut bad = d.clone();
    bad.spoils = Some("bios");
    assert_eq!(replace_loaders(&mut bad, Slot::B, &KEYS), Err(Problem::Damaged));
    assert_eq!(bad.loaders(), [2, 2, 1]);
    // The slot's own copy of one is damaged.
    let mut bad = d.clone();
    bad.files.get_mut(&("B", "loader/BOOTX64.EFI".into())).unwrap()[5] ^= 1;
    assert_eq!(replace_loaders(&mut bad, Slot::B, &KEYS), Err(Problem::Damaged));
    assert_eq!(bad.loaders(), [1, 2, 2]);
    // A disk without a BIOS loader, or from which somebody took a UEFI one: neither is made.
    d.bios = None;
    d.uefi.remove("BOOTAA64.EFI");
    assert_eq!(replace_loaders(&mut d, Slot::B, &KEYS), Ok(vec!["BOOTX64.EFI".to_string()]));
    assert!(!d.uefi.contains_key("BOOTAA64.EFI"));
}

/// The release keys are replaced: an update signed with the new ones brings the list that names them.
#[test]
fn an_update_may_bring_new_keys() {
    let mut file = REKEYED.file();
    let up = Update::open(&mut file, &KEYS).unwrap();
    let mut d = Pretend::new(Slot::A);
    assert_eq!(install(&up, &mut file, &mut d, Slot::A, 5, "x86_64"), Ok(()));
    // The list is in the slot, for the loader. The old system still counts, for falling back.
    let list = REKEYED.keys.as_ref().unwrap();
    assert_eq!(d.files.get(&("B", "keys".into())), Some(&list.0));
    assert_eq!(d.files.get(&("B", "keys.sig".into())), Some(&list.1));
    assert_eq!(installed(&mut d, Slot::B, &KEYS).unwrap().version, "2.0.2");
    assert_eq!(installed(&mut d, Slot::A, &KEYS).unwrap().version, "2.0.1");
    // Programs that have the new list built in no longer take what the old keys signed.
    assert_eq!(installed(&mut d, Slot::B, &NEW_LIST).unwrap().version, "2.0.2");
    assert!(installed(&mut d, Slot::A, &NEW_LIST).is_none());
    assert!(matches!(Update::open(&mut NEW.file(), &NEW_LIST), Err(Problem::NotTrusted(_))));
    // An update without a list leaves none from the one before.
    let _ = d.start();
    assert_eq!(good(&mut d, Slot::B), Ok(true));
    d.put(Slot::A, &REKEYED);
    d.files.insert(("A", "keys".into()), list.0.clone());
    assert_eq!(update(&mut d, Slot::B), Ok(()));
    assert!(!d.files.contains_key(&("A", "keys".into())));
}

#[test]
fn a_list_of_keys_is_worth_what_its_signatures_are() {
    let open = |s: &Signed| Update::open(&mut s.file(), &KEYS).map(|_| ());
    let (list, by) = REKEYED.keys.clone().unwrap();
    let with = |keys| {
        let r = &*REKEYED;
        let (files, text) = (r.files.clone(), r.text.clone());
        Signed { files, text, signatures: r.signatures.clone(), keys }
    };
    assert_eq!(open(&with(Some((list.clone(), by.clone())))), Ok(()));
    assert!(matches!(open(&with(None)), Err(Problem::NotTrusted(_))));
    let mut changed = list.clone();
    changed[20] ^= 1;
    assert!(matches!(open(&with(Some((changed, by)))), Err(Problem::NotTrusted(_))));
    let manifests = REKEYED.signatures.clone();
    assert!(matches!(open(&with(Some((list, manifests)))), Err(Problem::NotTrusted(_))));
}
