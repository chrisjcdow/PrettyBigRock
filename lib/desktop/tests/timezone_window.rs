// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! The Time zone window (`pbr_desktop::timezone_window`) with sandstone's harness: its regions
//! and search, what Use, Add and Remove ask the desktop for, Close and Escape, and its look
//! (`tests/pictures/desktop/timezone-dialog-*.png`).

use pbr_desktop::timezone_window::{
    self, BEYOND_REGION, Place, Request, SETTLED, SOLAR_REGION, TimezoneWindow, UTC_REGION,
    settings,
};
use pbr_sandstone::testing::Harness;
use pbr_sandstone::{App, Key, WindowId};
use pbr_window::Event;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/pictures/desktop")
}

fn names(places: &[Place]) -> Vec<&str> {
    places.iter().map(|p| p.zone.as_str()).collect()
}

fn open(timezone: Option<&str>, clocks: &[&str]) -> Harness<TimezoneWindow> {
    let clocks: Vec<String> = clocks.iter().map(|c| c.to_string()).collect();
    Harness::new(TimezoneWindow::new(timezone, &clocks), settings())
}

/// A click on row `n` of the list with id `list` (a 1 pixel edge, a 21 high heading, then
/// rows of 20).
fn click_row(h: &mut Harness<TimezoneWindow>, list: &str, n: i32) {
    let (id, l) = h.find(list).expect(list);
    h.click_in(id, l.rect.x + 30, l.rect.y + 1 + 21 + 20 * n + 10);
}

#[test]
fn the_regions_are_earths_then_utc_then_other_worlds() {
    let r = timezone_window::regions();
    assert_eq!(
        r,
        [
            "Africa",
            "America",
            "Antarctica",
            "Asia",
            "Atlantic",
            "Australia",
            "Europe",
            "Indian",
            "Pacific",
            UTC_REGION,
            SOLAR_REGION,
            BEYOND_REGION
        ]
    );
}

#[test]
fn a_region_lists_its_places_without_the_region() {
    let europe = timezone_window::places_in("Europe");
    let london = europe.iter().find(|p| p.zone == "Europe/London").expect("London");
    assert_eq!((london.name.as_str(), london.region.as_str()), ("London", "Europe"));
    assert!(europe.iter().all(|p| p.region == "Europe" && !p.name.contains('_')));
    // `_` is a space, and a country between the region and the place stays.
    let america = timezone_window::places_in("America");
    assert!(america.iter().any(|p| p.name == "New York"));
    assert!(america.iter().any(|p| p.name == "Argentina/Buenos Aires"));
    // A place's comment is there where the database has one.
    let africa = timezone_window::places_in("Africa");
    assert!(africa.iter().any(|p| p.zone == "Africa/Johannesburg"));
    // The Sun's other worlds, from the Sun outwards, then those beyond; and UTC alone.
    let solar = timezone_window::places_in(SOLAR_REGION);
    let solar = names(&solar);
    assert_eq!(solar[..3], ["Mercury/Caloris", "Mercury/Rachmaninoff", "Venus/Maxwell_Montes"]);
    assert!(solar.contains(&"Mars/Jezero") && solar.contains(&"Voyager-1"));
    let beyond = timezone_window::places_in(BEYOND_REGION);
    assert_eq!(beyond[0].name, "Proxima Centauri/b");
    assert_eq!(names(&timezone_window::places_in(UTC_REGION)), ["UTC"]);
    // Never a raw offset or an `Etc` zone, and every place is a clock the settings accept.
    for region in timezone_window::regions() {
        for p in timezone_window::places_in(&region) {
            assert!(!p.zone.starts_with("Etc/") && !p.zone.starts_with(['+', '-']), "{}", p.zone);
            assert!(pbr_tz::clock(&p.zone).is_some(), "{}", p.zone);
        }
    }
}

#[test]
fn search_looks_through_every_region_ignoring_case() {
    assert_eq!(names(&timezone_window::search("london")), ["Europe/London"]);
    assert_eq!(names(&timezone_window::search("LONDON")), ["Europe/London"]);
    assert_eq!(names(&timezone_window::search("york")), ["America/New_York"]);
    assert!(names(&timezone_window::search("johan")).contains(&"Africa/Johannesburg"));
    // Words may be anywhere in the name or comment, and all must match.
    assert!(
        names(&timezone_window::search("buenos aires")).contains(&"America/Argentina/Buenos_Aires")
    );
    assert!(timezone_window::search("london zzzz").is_empty());
    // Other worlds and UTC are searched too.
    assert_eq!(names(&timezone_window::search("jezero")), ["Mars/Jezero"]);
    assert_eq!(names(&timezone_window::search("utc")), ["UTC"]);
    // No words, nothing found.
    assert!(timezone_window::search("   ").is_empty());
}

#[test]
fn it_opens_on_the_zone_in_use() {
    let h = open(Some("Europe/London"), &[]);
    assert_eq!(h.app().title(), "Time zone");
    assert_eq!(h.app().region(), "Europe");
    assert_eq!(h.app().picked(), Some("Europe/London"));
    assert_eq!(
        h.app().lines(),
        [
            "current Europe/London",
            "extra []",
            "region Europe",
            "query []",
            &format!("shown {}", h.app().shown().len()),
            "selected Europe/London"
        ]
    );
    // Nothing set is UTC, which is in the UTC region; a fixed offset isn't in the lists.
    assert_eq!(open(None, &[]).app().region(), "UTC");
    let h = open(Some("+02:00"), &[]);
    assert_eq!((h.app().region(), h.app().picked()), ("Africa", None));
    // An old name opens on the new one's place.
    assert_eq!(open(Some("Asia/Calcutta"), &[]).app().picked(), Some("Asia/Kolkata"));
    // The search box has the keyboard, so typing searches at once.
    assert!(open(None, &[]).focused().is_some_and(|f| f.key.as_deref() == Some("search")));
}

#[test]
fn typing_searches_and_use_asks_for_the_place() {
    let mut h = open(None, &[]);
    h.type_text("london");
    assert_eq!(names(h.app().shown()), ["Europe/London"]);
    assert_eq!(h.app().picked(), None);
    // Use has nothing to use yet.
    h.click_on("Use");
    assert_eq!(h.app_mut().take_request(), None);
    click_row(&mut h, "places", 0);
    assert_eq!(h.app().picked(), Some("Europe/London"));
    h.click_on("Use");
    let request = h.app_mut().take_request().expect("a request");
    assert_eq!(request, Request::Timezone("Europe/London".into()));
    h.app_mut().accepted(&request);
    h.send(Event::Notified(SETTLED));
    assert_eq!(h.app().timezone(), "Europe/London");
    assert!(h.find("status").unwrap().1.what.label.contains("now Europe/London"));
    // Using the zone already in use asks for nothing.
    h.click_on("Use");
    assert_eq!(h.app_mut().take_request(), None);
}

#[test]
fn picking_a_region_lists_it_and_ends_a_search() {
    let mut h = open(None, &[]);
    h.type_text("london");
    // Europe is the seventh row.
    click_row(&mut h, "regions", 6);
    assert_eq!(h.app().region(), "Europe");
    assert!(h.app().shown().len() > 20);
    assert!(h.app().lines().contains(&"query []".to_string()));
    // The list's first place can be chosen with a double click.
    let (id, l) = h.find("places").unwrap();
    h.double_click(l.rect.x + 30, l.rect.y + 1 + 21 + 10);
    let _ = id;
    let first = h.app().shown()[0].zone.clone();
    assert_eq!(h.app_mut().take_request(), Some(Request::Timezone(first)));
}

#[test]
fn enter_in_the_search_picks_the_first_find() {
    let mut h = open(None, &[]);
    h.type_text("jezero");
    h.key(Key::Enter);
    assert_eq!(h.app().picked(), Some("Mars/Jezero"));
}

#[test]
fn add_and_remove_set_the_extra_clocks() {
    let mut h = open(None, &[]);
    h.type_text("london");
    click_row(&mut h, "places", 0);
    h.click_on("Add");
    let request = h.app_mut().take_request().unwrap();
    assert_eq!(request, Request::Clocks(vec!["Europe/London".into()]));
    h.app_mut().accepted(&request);
    h.refresh();
    assert_eq!(h.app().clocks(), ["Europe/London"]);
    // The same place twice is refused, and says so.
    h.click_on("Add");
    assert_eq!(h.app_mut().take_request(), None);
    assert!(h.find("status").unwrap().1.what.label.contains("shown already"));
    // Mars's Jezero beside it.
    click_row(&mut h, "regions", 10);
    assert_eq!(h.app().region(), SOLAR_REGION);
    let (id, l) = h.find("search").unwrap();
    h.click_in(id, l.rect.x + 30, l.rect.y + 8);
    h.type_text("jezero");
    click_row(&mut h, "places", 0);
    h.click_on("Add");
    let request = h.app_mut().take_request().unwrap();
    assert_eq!(request, Request::Clocks(vec!["Europe/London".into(), "Mars/Jezero".into()]));
    h.app_mut().accepted(&request);
    h.refresh();
    // Remove takes the picked clock away; the last one leaves the empty list, which the
    // desktop turns into removing the setting.
    click_row(&mut h, "clocks", 0);
    h.click_on("Remove");
    let request = h.app_mut().take_request().unwrap();
    assert_eq!(request, Request::Clocks(vec!["Mars/Jezero".into()]));
    h.app_mut().accepted(&request);
    h.refresh();
    click_row(&mut h, "clocks", 0);
    h.click_on("Remove");
    let request = h.app_mut().take_request().unwrap();
    assert_eq!(request, Request::Clocks(vec![]));
    h.app_mut().accepted(&request);
    h.refresh();
    assert!(h.app().clocks().is_empty());
    // Remove with nothing picked does nothing.
    h.click_on("Remove");
    assert_eq!(h.app_mut().take_request(), None);
}

#[test]
fn a_world_with_no_time_of_day_can_only_be_an_extra_clock() {
    let mut h = open(None, &[]);
    h.type_text("voyager-1");
    click_row(&mut h, "places", 0);
    assert_eq!(h.app().picked(), Some("Voyager-1"));
    assert!(h.find("status").unwrap().1.what.label.contains("no time of day we know"));
    h.click_on("Use");
    assert_eq!(h.app_mut().take_request(), None);
    let (_, l) = h.find("places").unwrap();
    h.double_click(l.rect.x + 30, l.rect.y + 1 + 21 + 10);
    assert_eq!(h.app_mut().take_request(), None);
    h.click_on("Add");
    let request = h.app_mut().take_request().unwrap();
    assert_eq!(request, Request::Clocks(vec!["Voyager-1".into()]));
    h.app_mut().accepted(&request);
    assert_eq!(h.app().clocks(), ["Voyager-1"]);
    // Titan has a time of day, so it can be either.
    let mut h = open(Some("Titan/Huygens"), &[]);
    assert_eq!((h.app().region(), h.app().picked()), (SOLAR_REGION, Some("Titan/Huygens")));
    h.refresh();
}

#[test]
fn at_most_four_extra_clocks() {
    let mut h = open(None, &["Europe/London", "Africa/Johannesburg", "Asia/Tokyo", "Mars/Gale"]);
    h.type_text("paris");
    click_row(&mut h, "places", 0);
    h.click_on("Add");
    assert_eq!(h.app_mut().take_request(), None);
    // (Add is switched off with four, so nothing was even asked; the message is for a keyboard.)
    assert_eq!(h.app().clocks().len(), 4);
}

#[test]
fn old_names_and_repeats_in_the_settings_are_tidied() {
    let h = open(None, &["Asia/Calcutta", "Asia/Kolkata", "+05:30", "nonsense"]);
    assert_eq!(h.app().clocks(), ["Asia/Calcutta", "+05:30"]);
}

#[test]
fn a_refusal_is_said_and_changes_nothing() {
    let mut h = open(None, &[]);
    h.type_text("london");
    click_row(&mut h, "places", 0);
    h.click_on("Use");
    assert!(h.app_mut().take_request().is_some());
    h.app_mut().refused("not allowed");
    h.send(Event::Notified(SETTLED));
    assert_eq!(h.app().timezone(), "UTC");
    assert!(h.find("status").unwrap().1.what.label.contains("not allowed"));
}

#[test]
fn a_change_made_elsewhere_is_shown() {
    let mut h = open(None, &[]);
    h.app_mut().settings_changed(Some("Asia/Tokyo"), &["Europe/London".to_string()]);
    h.send(Event::Notified(SETTLED));
    assert_eq!(h.app().timezone(), "Asia/Tokyo");
    assert_eq!(h.app().clocks(), ["Europe/London"]);
}

#[test]
fn close_escape_and_the_close_button_end_it() {
    let mut h = open(None, &[]);
    h.click_on("Close");
    assert!(h.finished());
    assert_eq!(h.app_mut().take_log(), ["closed"]);
    let mut h = open(None, &[]);
    h.key(Key::Escape);
    assert!(h.finished() && h.app_mut().take_request().is_none());
    let mut h = open(None, &[]);
    h.close(WindowId::MAIN);
    assert!(h.finished());
}

#[test]
fn it_fits_a_2x_screen_of_1024_x_768() {
    let (w, h) = settings().size;
    assert!(w <= 512 && h + 38 + 28 <= 384);
}

#[test]
fn how_it_looks() {
    for (factor, name) in [(1, "timezone-dialog-1x"), (2, "timezone-dialog-2x")] {
        let clocks = ["America/New_York".to_string(), "Mars/Jezero".to_string()];
        let h = Harness::with_scale(
            TimezoneWindow::new(Some("Europe/London"), &clocks),
            settings(),
            factor,
        );
        h.check_window_picture_in(WindowId::MAIN, &dir(), name);
    }
    // The Solar System's places, with a world that can only be an extra clock picked.
    let clocks = ["Titan/Huygens".to_string(), "TRAPPIST-1/e".to_string()];
    let mut h = Harness::new(TimezoneWindow::new(None, &clocks), settings());
    click_row(&mut h, "regions", 10);
    click_row(&mut h, "places", 5);
    h.check_window_picture_in(WindowId::MAIN, &dir(), "timezone-dialog-solar-system");
}
