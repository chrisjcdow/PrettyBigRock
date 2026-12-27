// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The Time zone window: choosing the clock's time zone and the extra clocks, from the menu of a
//! right click on the taskbar's clock (docs/design/0041-time-zones-and-kinds-of-file.md,
//! decisions 5 and 10, and section 3).
//!
//! Down the left are the **regions** (Africa, America, ... from the first part of the zones'
//! names, then UTC, then the Solar System and Beyond, other worlds' clocks, note 0044); beside them the **places** of the chosen region, each with the
//! tz database's comment, and above them a search box that looks through every region at once.
//! **Use** makes the chosen place the clock's time zone. At the right, **Also show** lists the
//! extra clocks (up to four, none twice): **Add** puts the chosen place there, **Remove** takes
//! the one picked in that list away. A world with no time of day we know (a spacecraft, a star)
//! can be added there, where its clock shows its distance, but not used as the time zone. The window offers places and UTC only, never a bare offset
//! such as `+00:00` (decision 5: nobody should pick `+00:00` in London and be an hour wrong all
//! summer); an offset is typed with `set timezone`.
//!
//! Like the Wallpaper window ([`crate::wallpaper_window`]) this is a sandstone app the desktop
//! runs in its own event loop. An *app* in sandstone is a type that describes its window in
//! [`App::view`] from its state, and changes that state in [`App::update`] when the user does
//! something. It can't reach the users service, so Use, Add and Remove leave a [`Request`] that
//! the desktop takes with [`TimezoneWindow::take_request`], carries out (it sets `timezone` or
//! `clocks` for the user) and answers with [`TimezoneWindow::accepted`] or
//! [`TimezoneWindow::refused`]; it then sends [`SETTLED`], which arrives at [`App::notified`],
//! so the window draws what happened.
//!
//! No extra clocks is the empty list: the desktop asks the users service to set `clocks` to
//! nothing, which removes the setting (it is back to its default, none).

use crate::clock;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use pbr_sandstone::{
    App, Button, Column, Context, Element, Identify, Label, Length, List, ListColumn, ListRow, Row,
    Settings, Stretch, TextField, Theme,
};

/// What the desktop sends the window (as bit 8 of a notification, the first bit an app may use)
/// after it has answered a request, so the window draws what happened.
pub const SETTLED: u64 = 1 << 8;

/// The most extra clocks (note 0041, decision 10).
pub const MAX_CLOCKS: usize = pbr_manifest::settings::MAX_CLOCKS;

/// The region that holds UTC alone.
pub const UTC_REGION: &str = "UTC";
/// The region of the Sun's other worlds, Mars among them, from the Sun outwards.
pub const SOLAR_REGION: &str = "Solar System";
/// The region of the worlds beyond.
pub const BEYOND_REGION: &str = "Beyond";

/// The window's size, in logical pixels: it fits a 2x screen of 1024 x 768 (512 x 384 logical)
/// with the taskbar and the title bar. The lists scroll when it is made smaller.
pub fn settings() -> Settings {
    Settings { size: (512, 316), resizable: true, min_size: (440, 260), over: None, system: false }
}

/// A place to choose: a zone with the words to show for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The zone's name, as the settings keep it: `Europe/London`, `Mars/Jezero`, `UTC`.
    pub zone: String,
    /// Its region: `Europe`, `UTC`, `Solar System`.
    pub region: String,
    /// The place without its region, with spaces for `_`: `Buenos Aires`, or
    /// `Argentina/Buenos Aires` where the database has a country between.
    pub name: String,
    /// The database's comment (`Crozet`), or what a place on another world is; may be empty.
    pub comment: String,
}

/// The regions to choose from: Earth's, from the first part of every zone's name, in order of
/// name; then `UTC`; then the other worlds'.
pub fn regions() -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for z in pbr_tz::zones() {
        let region = z.name.split('/').next().unwrap_or(z.name);
        if !found.iter().any(|r| r == region) {
            found.push(String::from(region));
        }
    }
    found.sort();
    found.extend([UTC_REGION, SOLAR_REGION, BEYOND_REGION].map(String::from));
    found
}

/// Every place there is: Earth's, then UTC, then the other worlds'.
fn all_places() -> Vec<Place> {
    let mut places: Vec<Place> = pbr_tz::zones()
        .filter_map(|z| {
            let (region, name) = z.name.split_once('/')?;
            Some(Place {
                zone: String::from(z.name),
                region: String::from(region),
                name: name.replace('_', " "),
                comment: String::from(z.comment),
            })
        })
        .collect();
    places.push(Place {
        zone: String::from(UTC_REGION),
        region: String::from(UTC_REGION),
        name: String::from(UTC_REGION),
        comment: String::from("Coordinated Universal Time"),
    });
    places.extend(pbr_tz::worlds().map(|w| Place {
        zone: String::from(w.name.as_str()),
        region: String::from(if w.beyond() { BEYOND_REGION } else { SOLAR_REGION }),
        name: w.name.replace('_', " "),
        comment: String::from(w.comment),
    }));
    places
}

/// The places of `region`, in order of name.
pub fn places_in(region: &str) -> Vec<Place> {
    all_places().into_iter().filter(|p| p.region == region).collect()
}

/// The words of a search, lower-case; none for a query of no words.
fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(|w| w.to_lowercase()).collect()
}

/// Whether `place` matches a search's `words`: each must be somewhere in the place's region and
/// name or its comment, ignoring case.
fn is_match(place: &Place, words: &[String]) -> bool {
    let text = format!("{} {} {}", place.region, place.name, place.comment).to_lowercase();
    words.iter().all(|w| text.contains(w.as_str()))
}

/// The places, in any region, that match `query` (see [`is_match`]). A query of no words
/// matches nothing (the window shows the region instead).
pub fn search(query: &str) -> Vec<Place> {
    let words = words(query);
    if words.is_empty() {
        return Vec::new();
    }
    all_places().into_iter().filter(|p| is_match(p, &words)).collect()
}

/// What the window asks the desktop to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Set the `timezone` setting to this zone.
    Timezone(String),
    /// Set the `clocks` setting to these zones; none removes it.
    Clocks(Vec<String>),
}

/// What the lists and buttons send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Region number `n` was picked.
    Region(usize),
    /// The search box's text changed.
    Query(String),
    /// Enter in the search box: pick the first place it found, if none is picked.
    Submit,
    /// Place number `n` of the places list was picked.
    Pick(usize),
    /// A double click on place `n`: use it.
    Activate(usize),
    /// Use the picked place as the time zone.
    Use,
    /// Add the picked place to the extra clocks.
    Add,
    /// Extra clock number `n` was picked.
    PickClock(usize),
    /// Remove the picked extra clock.
    Remove,
    /// Close the window.
    Close,
    /// The desktop has answered: draw what happened.
    Settled,
}

/// What is said under the lists.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Said {
    /// Nothing special: the window says what is picked.
    Nothing,
    Done(String),
    Failed(String),
}

/// The Time zone window's state.
pub struct TimezoneWindow {
    /// [`regions`], made once.
    regions: Vec<String>,
    /// All places, made once.
    everywhere: Vec<Place>,
    /// The region shown (an index into `regions`) when there is no query.
    region: usize,
    /// What the search box holds.
    query: String,
    /// The places the list shows: the region's, or what the query found.
    shown: Vec<Place>,
    /// The picked place (an index into `shown`).
    picked: Option<usize>,
    /// The `timezone` setting as the settings keep it (`UTC` if none).
    timezone: String,
    /// The `clocks` setting's zones.
    clocks: Vec<String>,
    /// The picked extra clock.
    picked_clock: Option<usize>,
    said: Said,
    pending: Option<Request>,
    log: Vec<String>,
}

impl TimezoneWindow {
    /// The window, with `timezone` (the setting's value; none is UTC) and the extra `clocks`
    /// (zone names) shown. The region and place of the zone in use start picked.
    pub fn new(timezone: Option<&str>, clocks: &[String]) -> Self {
        let regions = regions();
        let everywhere = all_places();
        let mut w = TimezoneWindow {
            region: 0,
            query: String::new(),
            shown: Vec::new(),
            picked: None,
            timezone: String::from(timezone.unwrap_or("UTC")),
            clocks: Vec::new(),
            picked_clock: None,
            said: Said::Nothing,
            pending: None,
            log: Vec::new(),
            regions,
            everywhere,
        };
        w.set_clocks(clocks);
        // Start where the zone in use is, when it is a place in the list (a fixed offset isn't).
        // (By zone, not by name: the setting `UTC` is the database's `Etc/UTC`, and an old name
        // is its new one's zone.)
        let current = pbr_tz::setting(&w.timezone);
        let place =
            current.and_then(|c| w.everywhere.iter().find(|p| pbr_tz::setting(&p.zone) == Some(c)));
        if let Some(place) = place {
            w.region = w.regions.iter().position(|r| *r == place.region).unwrap_or(0);
            let zone = place.zone.clone();
            w.refresh();
            w.picked = w.shown.iter().position(|p| p.zone == zone);
        } else {
            w.refresh();
        }
        w
    }

    /// Stores `names` as the extra clocks, as written, with names that aren't zones, repeats (an
    /// old name and its new one are the same zone) and anything past the most dropped.
    fn set_clocks(&mut self, names: &[String]) {
        self.clocks.clear();
        for n in names {
            let Some(zone) = pbr_tz::clock(n) else { continue };
            let again = self.clocks.iter().any(|c| pbr_tz::clock(c) == Some(zone));
            if !again && self.clocks.len() < MAX_CLOCKS {
                self.clocks.push(n.clone());
            }
        }
        self.picked_clock = None;
    }

    /// Makes the list of places from the region or the query.
    fn refresh(&mut self) {
        self.shown = if self.query.trim().is_empty() {
            let region = self.regions.get(self.region).map(String::as_str).unwrap_or("");
            self.everywhere.iter().filter(|p| p.region == region).cloned().collect()
        } else {
            let words = words(&self.query);
            self.everywhere.iter().filter(|p| is_match(p, &words)).cloned().collect()
        };
    }

    /// The `timezone` setting as the window knows it.
    pub fn timezone(&self) -> &str {
        &self.timezone
    }

    /// The extra clocks as the window knows them (zone names).
    pub fn clocks(&self) -> &[String] {
        &self.clocks
    }

    /// The zone of the picked place.
    pub fn picked(&self) -> Option<&str> {
        self.picked.and_then(|i| self.shown.get(i)).map(|p| p.zone.as_str())
    }

    /// The region shown, when no search is in the box.
    pub fn region(&self) -> &str {
        self.regions.get(self.region).map(String::as_str).unwrap_or("")
    }

    /// The places the list shows.
    pub fn shown(&self) -> &[Place] {
        &self.shown
    }

    /// What the last Use, Add or Remove asked for, for the desktop to carry out.
    pub fn take_request(&mut self) -> Option<Request> {
        self.pending.take()
    }

    /// The desktop carried `request` out.
    pub fn accepted(&mut self, request: &Request) {
        match request {
            Request::Timezone(zone) => {
                self.timezone = zone.clone();
                self.said = Said::Done(format!("The time zone is now {zone}."));
            }
            Request::Clocks(zones) => {
                self.set_clocks(zones);
                self.said = Said::Done(if self.clocks.is_empty() {
                    String::from("No extra clocks.")
                } else {
                    format!("Also showing {}.", self.clocks.join(", "))
                });
            }
        }
    }

    /// The desktop couldn't carry the request out, with `why`: nothing changed.
    pub fn refused(&mut self, why: &str) {
        self.said = Said::Failed(format!("It couldn't be changed: {why}"));
    }

    /// The settings were changed from elsewhere (`set timezone` in a terminal, say): show them.
    pub fn settings_changed(&mut self, timezone: Option<&str>, clocks: &[String]) {
        self.timezone = String::from(timezone.unwrap_or("UTC"));
        self.set_clocks(clocks);
    }

    /// What happened since last asked, for the desktop's log.
    pub fn take_log(&mut self) -> Vec<String> {
        core::mem::take(&mut self.log)
    }

    /// What the window shows, as lines for the desktop's log (the test runner reads them):
    /// `current ZONE`, `extra [ZONE|ZONE]`, `region NAME`, `query [TEXT]`, `shown N`, and
    /// `selected ZONE` (`none` if nothing is picked). Lists and text are in brackets, so that an
    /// empty one doesn't end a line with a space, which a log may trim.
    pub fn lines(&self) -> Vec<String> {
        vec![
            format!("current {}", self.timezone),
            format!("extra [{}]", self.clocks.join("|")),
            format!("region {}", self.region()),
            format!("query [{}]", self.query),
            format!("shown {}", self.shown.len()),
            format!("selected {}", self.picked().unwrap_or("none")),
        ]
    }

    /// The words under the lists.
    fn status(&self) -> (String, bool) {
        match &self.said {
            Said::Done(t) => (t.clone(), false),
            Said::Failed(t) => (t.clone(), true),
            Said::Nothing => (
                match self.picked() {
                    Some(zone) if pbr_tz::setting(zone).is_none() => {
                        format!("{zone} has no time of day we know, but can be an extra clock.")
                    }
                    // The list has little room for comments, so the picked one is here in full.
                    Some(zone) => match self.picked.and_then(|i| self.shown.get(i)) {
                        Some(p) if !p.comment.is_empty() => format!("{zone}: {}.", p.comment),
                        _ => format!("Picked {zone}."),
                    },
                    None => format!("The time zone is {}.", self.timezone),
                },
                false,
            ),
        }
    }

    /// What a place is called in the list: its name, and its region too when the list is the
    /// result of a search (which crosses regions).
    fn row_name(&self, p: &Place) -> String {
        if self.query.trim().is_empty() {
            p.name.clone()
        } else {
            format!("{}, {}", p.name, p.region)
        }
    }
}

impl App for TimezoneWindow {
    type Message = Message;

    fn view(&self) -> Element<'_, Message> {
        let t = Theme::STANDARD;
        let searching = !self.query.trim().is_empty();

        let region_rows: Vec<ListRow<'_>> =
            self.regions.iter().map(|r| ListRow::new().cell(r.as_str())).collect();
        let regions = List::new(vec![ListColumn::new("Region", Length::Fill)], region_rows)
            .selected((!searching).then_some(self.region))
            .on_select(Message::Region)
            .width(Length::Fixed(110))
            .id("regions");

        let place_rows: Vec<ListRow<'_>> = self
            .shown
            .iter()
            .map(|p| ListRow::new().cell(self.row_name(p)).cell(p.comment.as_str()))
            .collect();
        let places = List::new(
            vec![
                ListColumn::new("Place", Length::Fixed(124)),
                ListColumn::new("Comment", Length::Fill),
            ],
            place_rows,
        )
        .selected(self.picked)
        .on_select(Message::Pick)
        .on_activate(Message::Activate)
        .empty("No place matches.")
        .id("places");

        let search = TextField::new(&self.query)
            .placeholder("Search for a place")
            .on_input(Message::Query)
            .on_submit(Message::Submit)
            .id("search");

        let clock_rows: Vec<ListRow<'_>> = self
            .clocks
            .iter()
            .map(|c| {
                let label = pbr_tz::clock(c).map(|z| clock::label(&z)).unwrap_or_else(|| c.clone());
                ListRow::new().cell(label)
            })
            .collect();
        let clocks = List::new(vec![ListColumn::new("Also show", Length::Fill)], clock_rows)
            .selected(self.picked_clock)
            .on_select(Message::PickClock)
            .empty("No extra clocks.")
            .id("clocks");

        // The time zone must tell the time; an extra clock may show a distance instead.
        let can_use = self.picked().is_some_and(|z| pbr_tz::setting(z).is_some());
        let can_add = self.picked().is_some() && self.clocks.len() < MAX_CLOCKS;
        let buttons = Row::new()
            .spacing(6)
            .push(
                Button::new("Add")
                    .on_press_maybe(can_add.then_some(Message::Add))
                    .width(Length::Fixed(68))
                    .id("add"),
            )
            .push(
                Button::new("Remove")
                    .on_press_maybe(self.picked_clock.map(|_| Message::Remove))
                    .width(Length::Fixed(68))
                    .id("remove"),
            );

        let middle = Column::new().spacing(6).push(search).push(places);
        let right = Column::new().spacing(6).width(Length::Fixed(146)).push(clocks).push(buttons);
        let (text, failed) = self.status();
        let colour = if failed { t.error } else { t.text_dim };

        Column::new()
            .padding(12)
            .spacing(8)
            .push(
                Row::new()
                    .spacing(8)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .push(regions)
                    .push(middle.width(Length::Fill).height(Length::Fill))
                    .push(right.height(Length::Fill)),
            )
            .push(Label::new(&text).colour(colour).wrap().id("status"))
            .push(
                Row::new()
                    .spacing(8)
                    .width(Length::Fill)
                    .push(Stretch::new())
                    .push(
                        Button::new("Use")
                            .on_press_maybe(can_use.then_some(Message::Use))
                            .default()
                            .width(Length::Fixed(80))
                            .id("use"),
                    )
                    .push(
                        Button::new("Close")
                            .on_press(Message::Close)
                            .cancel()
                            .width(Length::Fixed(80))
                            .id("close"),
                    ),
            )
            .into()
    }

    fn title(&self) -> String {
        String::from("Time zone")
    }

    fn start(&mut self, cx: &mut Context<'_, Message>) {
        // Typing searches at once.
        cx.focus("search");
    }

    fn notified(&self, bits: u64) -> Option<Message> {
        (bits & SETTLED != 0).then_some(Message::Settled)
    }

    fn update(&mut self, message: Message, cx: &mut Context<'_, Message>) {
        match message {
            Message::Region(n) if n < self.regions.len() => {
                // Picking a region ends a search.
                self.region = n;
                self.query.clear();
                self.picked = None;
                self.said = Said::Nothing;
                self.refresh();
            }
            Message::Region(_) => {}
            Message::Query(text) => {
                // The place picked stays picked if the new list still has it.
                let keep = self.picked().map(String::from);
                self.query = text;
                self.said = Said::Nothing;
                self.refresh();
                self.picked = keep.and_then(|z| self.shown.iter().position(|p| p.zone == z));
            }
            Message::Submit => {
                if self.picked.is_none() && !self.shown.is_empty() {
                    self.picked = Some(0);
                }
            }
            Message::Pick(n) if n < self.shown.len() => {
                self.picked = Some(n);
                self.said = Said::Nothing;
            }
            Message::Pick(_) => {}
            Message::Activate(n) if n < self.shown.len() => {
                self.picked = Some(n);
                self.ask_use();
            }
            Message::Activate(_) => {}
            Message::Use => self.ask_use(),
            Message::Add => self.ask_add(),
            Message::PickClock(n) if n < self.clocks.len() => self.picked_clock = Some(n),
            Message::PickClock(_) => {}
            Message::Remove => {
                if let Some(n) = self.picked_clock.filter(|n| *n < self.clocks.len()) {
                    let mut left = self.clocks.clone();
                    left.remove(n);
                    self.pending = Some(Request::Clocks(left));
                }
            }
            Message::Close => {
                self.log.push(String::from("closed"));
                cx.quit();
            }
            Message::Settled => {}
        }
    }
}

impl TimezoneWindow {
    /// Asks for the picked place as the time zone, unless it is the zone already in use.
    fn ask_use(&mut self) {
        let Some(zone) = self.picked().map(String::from) else { return };
        // A double click asks too, where the button would be switched off: the words under the
        // lists already say why not.
        if pbr_tz::setting(&zone).is_none() {
            return;
        }
        let same = pbr_tz::setting(&zone) == pbr_tz::setting(&self.timezone);
        if same {
            self.said = Said::Done(format!("The time zone is already {zone}."));
        } else {
            self.pending = Some(Request::Timezone(zone));
        }
    }

    /// Asks for the picked place to be added to the extra clocks, unless that makes five or it
    /// is there already.
    fn ask_add(&mut self) {
        let Some(zone) = self.picked().map(String::from) else { return };
        if self.clocks.len() >= MAX_CLOCKS {
            self.said = Said::Failed(format!("Up to {MAX_CLOCKS} extra clocks: remove one first."));
        } else if self.clocks.iter().any(|c| pbr_tz::clock(c) == pbr_tz::clock(&zone)) {
            self.said = Said::Failed(format!("{zone} is shown already."));
        } else {
            let mut all = self.clocks.clone();
            all.push(zone);
            self.pending = Some(Request::Clocks(all));
        }
    }
}
