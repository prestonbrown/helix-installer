// SPDX-License-Identifier: GPL-3.0-or-later

use helix_installer_core::discovery::sweep::{order_ifaces, subnet_targets, sweep, Iface};
use helix_installer_core::discovery::{
    manual_host, merge, parse_flashforge_reply, probe_host, Candidate,
};
use helix_installer_core::facts::Facts;
use helix_installer_core::manifest::MoonrakerProbe;
use helix_installer_core::steps::probe::moonraker_facts;
use helix_installer_core::transport::fake::{FakeMoonraker, FakeNet};
use helix_installer_core::transport::Host;
use serde_json::{json, Value};
use std::net::Ipv4Addr;

/// A 276-byte modern FlashForge discovery reply laid out as documented in
/// GhostTypes/ff-5mp-api-py (`flashforge/discovery/discovery.py`). Synthetic, not a capture.
fn flashforge_reply(name: &str, product_id: u16, serial: &str) -> Vec<u8> {
    let mut b = vec![0u8; 276];
    b[..name.len()].copy_from_slice(name.as_bytes());
    b[0x84..0x86].copy_from_slice(&8899u16.to_be_bytes());
    b[0x86..0x88].copy_from_slice(&0x2B71u16.to_be_bytes());
    b[0x88..0x8A].copy_from_slice(&product_id.to_be_bytes());
    b[0x8C..0x8E].copy_from_slice(&0x5A02u16.to_be_bytes());
    b[0x8E..0x90].copy_from_slice(&8898u16.to_be_bytes());
    b[0x92..0x92 + serial.len()].copy_from_slice(serial.as_bytes());
    b
}

fn facts(pairs: &[(&str, Value)]) -> Facts {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

#[test]
fn flashforge_reply_gives_model_and_serial() {
    let f = parse_flashforge_reply(&flashforge_reply("AD5X", 0x0026, "SNMOMC9900001")).unwrap();
    assert_eq!(f["flashforge_udp.model"], json!("AD5X"));
    assert_eq!(f["flashforge_udp.serial"], json!("SNMOMC9900001"));
    assert_eq!(f["serial"], json!("SNMOMC9900001"));
    assert_eq!(f["model"], json!("AD5X"));
}

#[test]
fn flashforge_model_falls_back_to_the_printer_name() {
    let f = parse_flashforge_reply(&flashforge_reply("Adventurer 5M Pro", 0, "SN1")).unwrap();
    assert_eq!(f["flashforge_udp.model"], json!("Adventurer5MPro"));
}

#[test]
fn a_truncated_flashforge_reply_is_none() {
    let full = flashforge_reply("AD5X", 0x0026, "SN1");
    assert!(parse_flashforge_reply(&full[..200]).is_none());
    assert!(parse_flashforge_reply(&[]).is_none());
}

#[test]
fn a_flashforge_reply_without_a_serial_is_none() {
    assert!(parse_flashforge_reply(&flashforge_reply("AD5X", 0x0026, "")).is_none());
}

#[test]
fn one_printer_seen_twice_on_the_same_ip_is_one_candidate() {
    let a = Candidate::new(
        Host::new("192.168.1.50"),
        facts(&[("has_moonraker", json!(true))]),
    );
    let b = Candidate::new(
        Host::new("192.168.1.50"),
        facts(&[("klipper_hostname", json!("voron"))]),
    );
    let merged = merge(vec![a, b]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].facts["has_moonraker"], json!(true));
    assert_eq!(merged[0].facts["klipper_hostname"], json!("voron"));
}

#[test]
fn one_serial_on_two_ips_is_one_candidate() {
    let a = Candidate::new(
        Host::new("192.168.1.50"),
        facts(&[("serial", json!("SN1")), ("has_moonraker", json!(true))]),
    );
    let b = Candidate::new(
        Host::new("192.168.1.77"),
        facts(&[("serial", json!("SN1"))]),
    );
    let merged = merge(vec![a, b]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].key, "SN1");
    assert_eq!(merged[0].host.addr, "192.168.1.50");
}

#[test]
fn a_serial_only_reply_joins_the_candidate_on_the_same_ip() {
    let mr = Candidate::new(
        Host::new("192.168.1.50"),
        facts(&[("has_moonraker", json!(true))]),
    );
    let ff = Candidate::new(
        Host::new("192.168.1.50"),
        facts(&[("serial", json!("SN1"))]),
    );
    let merged = merge(vec![mr, ff]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].key, "SN1");
    assert_eq!(merged[0].facts["has_moonraker"], json!(true));
}

#[test]
fn different_printers_stay_separate() {
    let a = Candidate::new(Host::new("192.168.1.50"), Facts::new());
    let b = Candidate::new(Host::new("192.168.1.51"), Facts::new());
    assert_eq!(merge(vec![a, b]).len(), 2);
}

#[test]
fn the_key_is_serial_then_mac_then_address() {
    let by_serial = Candidate::new(
        Host::new("10.0.0.2"),
        facts(&[("serial", json!("S")), ("mac", json!("aa:bb"))]),
    );
    let by_mac = Candidate::new(Host::new("10.0.0.2"), facts(&[("mac", json!("aa:bb"))]));
    let by_addr = Candidate::new(Host::new("10.0.0.2"), Facts::new());
    assert_eq!(by_serial.key, "S");
    assert_eq!(by_mac.key, "aa:bb");
    assert_eq!(by_addr.key, "10.0.0.2");
}

#[tokio::test]
async fn the_sweep_finds_open_ports_on_the_subnet_and_skips_itself() {
    let net = FakeNet::new();
    net.answer("192.168.7.20", 7125, None);
    net.answer("192.168.7.99", 7125, None);
    net.answer("192.168.7.5", 7125, None);
    net.answer("192.168.8.20", 7125, None);
    let own = Iface {
        ip: Ipv4Addr::new(192, 168, 7, 5),
        mask: Ipv4Addr::new(255, 255, 255, 0),
    };
    let mut found = sweep(
        &net,
        &[own],
        std::time::Duration::from_secs(5),
        &Default::default(),
    )
    .await;
    found.sort_by(|a, b| a.addr.cmp(&b.addr));
    let addrs: Vec<_> = found.iter().map(|h| h.addr.as_str()).collect();
    assert_eq!(addrs, ["192.168.7.20", "192.168.7.99"]);
}

#[tokio::test]
async fn a_sweep_counts_every_address_it_tries_and_the_ones_that_answer() {
    use helix_installer_core::discovery::{SearchProgress, SearchStage};
    let net = FakeNet::new();
    net.answer("192.168.7.20", 7125, None);
    net.answer("192.168.7.30", 80, None);
    let own = Iface {
        ip: Ipv4Addr::new(192, 168, 7, 5),
        mask: Ipv4Addr::new(255, 255, 255, 0),
    };
    let progress = SearchProgress::default();
    progress.begin(1_700_000_000);
    sweep(&net, &[own], std::time::Duration::from_secs(5), &progress).await;
    let v = progress.view().unwrap();
    assert_eq!(v.stage, SearchStage::Looking);
    assert_eq!((v.addresses, v.tried, v.answered), (253, 253, 2));
    assert_eq!(v.since_unix, 1_700_000_000);
    progress.end();
    assert_eq!(progress.view(), None, "an ended search shows nothing");
}

#[tokio::test]
async fn the_sweep_finds_moonraker_serving_on_port_80_where_7125_is_shut() {
    let net = FakeNet::new();
    net.answer("192.168.7.30", 80, None);
    net.answer("192.168.7.40", 7125, None);
    net.answer("192.168.7.40", 80, None);
    let own = Iface {
        ip: Ipv4Addr::new(192, 168, 7, 5),
        mask: Ipv4Addr::new(255, 255, 255, 0),
    };
    let mut found = sweep(
        &net,
        &[own],
        std::time::Duration::from_secs(5),
        &Default::default(),
    )
    .await;
    found.sort_by(|a, b| a.addr.cmp(&b.addr));
    let got: Vec<_> = found
        .iter()
        .map(|h| (h.addr.as_str(), h.moonraker_port))
        .collect();
    assert_eq!(got, [("192.168.7.30", 80), ("192.168.7.40", 7125)]);
}

#[tokio::test]
async fn moonraker_without_update_manager_still_has_moonraker() {
    let mr = FakeMoonraker::new();
    mr.set_printer_info("10.0.0.9", json!({"hostname": "voron", "state": "ready"}));
    mr.set_system_info(
        "10.0.0.9",
        json!({"system_info": {
            "cpu_info": {"processor": "aarch64"},
            "distribution": {"name": "Debian GNU/Linux 12"},
            "available_services": ["klipper", "helixscreen"]
        }}),
    );
    mr.set_objects_list("10.0.0.9", json!({"objects": ["extruder", "heater_bed"]}));
    let f = probe_host(&mr, &Host::new("10.0.0.9")).await.unwrap();
    assert_eq!(f["has_moonraker"], json!(true));
    assert_eq!(f["klipper_hostname"], json!("voron"));
    assert_eq!(f["cpu_arch"], json!("aarch64"));
    assert_eq!(f["os_distribution"], json!("Debian GNU/Linux 12"));
    assert_eq!(f["services"], json!(["klipper", "helixscreen"]));
    assert_eq!(f["klipper_objects"], json!(["extruder", "heater_bed"]));
    assert_eq!(f["helix_installed"], json!(true));
    assert!(!f.contains_key("helix_version"));
    assert!(!f.contains_key("serial"));
}

#[tokio::test]
async fn update_status_supplies_the_helix_version() {
    let mr = FakeMoonraker::new();
    mr.set_printer_info("10.0.0.9", json!({"hostname": "voron"}));
    mr.set_update_status(
        "10.0.0.9",
        json!({"version_info": {"helixscreen": {"version": "1.0.3"}}}),
    );
    let f = probe_host(&mr, &Host::new("10.0.0.9")).await.unwrap();
    assert_eq!(f["helix_installed"], json!(true));
    assert_eq!(f["helix_version"], json!("1.0.3"));
}

#[tokio::test]
async fn a_host_that_answers_nothing_is_not_a_moonraker() {
    let mr = FakeMoonraker::new();
    assert!(probe_host(&mr, &Host::new("10.0.0.9")).await.is_none());
}

#[test]
fn objects_list_facts_are_the_object_names() {
    let f = moonraker_facts(
        MoonrakerProbe::ObjectsList,
        &json!({"objects": ["extruder", 3, "fan"]}),
    );
    assert_eq!(f["klipper_objects"], json!(["extruder", "fan"]));
}

#[test]
fn manual_host_accepts_an_ip_and_rejects_text() {
    assert_eq!(manual_host(" 192.168.1.9 ").unwrap().addr, "192.168.1.9");
    assert!(manual_host("not an ip").is_err());
    assert!(manual_host("").is_err());
}

fn iface(ip: [u8; 4], prefix: u32) -> Iface {
    Iface {
        ip: Ipv4Addr::from(ip),
        mask: Ipv4Addr::from(u32::MAX << (32 - prefix)),
    }
}

#[test]
fn subnet_targets_stay_within_one_slash_24() {
    let t24 = subnet_targets(iface([192, 168, 1, 5], 24));
    assert_eq!(t24.len(), 253);
    assert!(!t24.contains(&Ipv4Addr::new(192, 168, 1, 5)));
    assert_eq!(t24[0], Ipv4Addr::new(192, 168, 1, 1));

    let t16 = subnet_targets(iface([10, 1, 7, 9], 16));
    assert_eq!(t16.len(), 253);
    assert!(t16.iter().all(|a| a.octets()[..3] == [10, 1, 7]));

    let t28 = subnet_targets(iface([192, 168, 1, 70], 28));
    assert_eq!(t28.len(), 13);
    assert_eq!(t28[0], Ipv4Addr::new(192, 168, 1, 65));
    assert_eq!(*t28.last().unwrap(), Ipv4Addr::new(192, 168, 1, 78));

    assert!(subnet_targets(iface([192, 168, 1, 70], 32)).is_empty());
}

fn named(name: &str, ip: [u8; 4], prefix: u32) -> (String, Iface) {
    (name.to_string(), iface(ip, prefix))
}

/// The interfaces of a Linux desktop running Docker and libvirt, in the order the OS lists them.
fn docker_box() -> Vec<(String, Iface)> {
    vec![
        named("docker0", [172, 17, 0, 1], 16),
        named("br-3f2a9c", [172, 18, 0, 1], 16),
        named("veth12ab", [172, 17, 0, 9], 24),
        named("virbr0", [192, 168, 122, 1], 24),
        named("wlan0", [192, 168, 30, 40], 24),
        named("eth1", [10, 20, 0, 7], 16),
        named("eth0", [192, 168, 1, 50], 24),
    ]
}

#[test]
fn the_default_route_interface_is_swept_first_and_bridges_are_skipped() {
    let order = order_ifaces(&docker_box(), Some(Ipv4Addr::new(192, 168, 30, 40)));
    assert_eq!(
        order,
        vec![iface([192, 168, 30, 40], 24), iface([192, 168, 1, 50], 24)]
    );
}

#[test]
fn a_wide_default_route_interface_is_still_swept() {
    let order = order_ifaces(&docker_box(), Some(Ipv4Addr::new(10, 20, 0, 7)));
    assert_eq!(
        order,
        vec![
            iface([10, 20, 0, 7], 16),
            iface([192, 168, 1, 50], 24),
            iface([192, 168, 30, 40], 24),
        ]
    );
}

#[test]
fn the_default_route_interface_is_kept_whatever_its_name() {
    let order = order_ifaces(&docker_box(), Some(Ipv4Addr::new(192, 168, 122, 1)));
    assert_eq!(order[0], iface([192, 168, 122, 1], 24));
}

#[test]
fn without_a_default_route_only_the_bridge_names_are_skipped() {
    let order = order_ifaces(&docker_box(), None);
    assert_eq!(
        order,
        vec![
            iface([10, 20, 0, 7], 16),
            iface([192, 168, 1, 50], 24),
            iface([192, 168, 30, 40], 24),
        ]
    );
}

#[test]
fn a_default_route_off_every_private_interface_counts_as_known() {
    // A public or CGNAT address on the default route: no LAN interface carries it, so the
    // wide ones are still skipped.
    let order = order_ifaces(&docker_box(), Some(Ipv4Addr::new(100, 64, 3, 2)));
    assert_eq!(
        order,
        vec![iface([192, 168, 1, 50], 24), iface([192, 168, 30, 40], 24)]
    );
}

#[tokio::test]
async fn the_sweep_covers_at_most_four_subnets() {
    let net = FakeNet::new();
    for third in 1..=5u8 {
        net.answer(&format!("10.0.{third}.20"), 7125, None);
    }
    let ifaces: Vec<Iface> = (1..=5u8).map(|t| iface([10, 0, t, 5], 24)).collect();
    let found = sweep(
        &net,
        &ifaces,
        std::time::Duration::from_secs(5),
        &Default::default(),
    )
    .await;
    assert_eq!(found.len(), 4);
}

fn mr_at(addr: &str, port: u16, name: &str) -> Candidate {
    let mut host = Host::new(addr);
    host.moonraker_port = port;
    Candidate::new(
        host,
        facts(&[
            ("has_moonraker", json!(true)),
            ("klipper_hostname", json!(name)),
        ]),
    )
}

#[test]
fn two_moonraker_ports_on_one_ip_stay_two_candidates() {
    let merged = merge(vec![
        mr_at("10.0.0.9", 7125, "a"),
        mr_at("10.0.0.9", 7126, "b"),
    ]);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].facts["klipper_hostname"], json!("a"));
    assert_eq!(merged[1].facts["klipper_hostname"], json!("b"));
    assert_ne!(merged[0].key, merged[1].key);
}

#[test]
fn a_flashforge_reply_and_one_moonraker_on_an_ip_are_one_candidate() {
    let ff = Candidate::new(Host::new("10.0.0.9"), facts(&[("serial", json!("SN1"))]));
    let merged = merge(vec![ff, mr_at("10.0.0.9", 7126, "a")]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].host.moonraker_port, 7126);
    assert_eq!(merged[0].key, "SN1");
}

#[test]
fn the_surviving_host_does_not_depend_on_order() {
    let udp = |addr: &str| Candidate::new(Host::new(addr), facts(&[("serial", json!("SN1"))]));
    let a = merge(vec![udp("10.0.0.9"), udp("10.0.0.3")]);
    let b = merge(vec![udp("10.0.0.3"), udp("10.0.0.9")]);
    assert_eq!(a[0].host.addr, "10.0.0.3");
    assert_eq!(b[0].host.addr, "10.0.0.3");
    let with_mr = merge(vec![udp("10.0.0.3"), {
        let mut c = mr_at("10.0.0.9", 7125, "x");
        c.facts.insert("serial".into(), json!("SN1"));
        Candidate::new(c.host, c.facts)
    }]);
    assert_eq!(with_mr[0].host.addr, "10.0.0.9");
}

#[test]
fn system_info_gives_the_board_model() {
    let f = moonraker_facts(
        MoonrakerProbe::SystemInfo,
        &json!({"system_info": {"cpu_info": {"processor": "aarch64", "model": "Raspberry Pi 4 Model B Rev 1.4"}}}),
    );
    assert_eq!(f["cpu_model"], json!("Raspberry Pi 4 Model B Rev 1.4"));
    let f = moonraker_facts(
        MoonrakerProbe::SystemInfo,
        &json!({"system_info": {"cpu_info": {}}}),
    );
    assert!(!f.contains_key("cpu_model"));
}

const RELEASE_INFO_DIR: &str = "config/mod_data/helixscreen";

fn forgex_release_info() -> Value {
    json!({
        "project_name": "helixscreen",
        "project_owner": "prestonbrown",
        "version": "v1.2.0-alpha.11",
        "asset_name": "helixscreen-ad5m.zip"
    })
}

fn forgex_without_update_manager_entry(mr: &FakeMoonraker) {
    mr.set_printer_info("10.0.0.9", json!({"hostname": "ad5m", "state": "ready"}));
    mr.set_update_status("10.0.0.9", json!({"version_info": {"klipper": {}}}));
}

#[tokio::test]
async fn a_forgex_install_shows_through_its_release_info() {
    let mr = FakeMoonraker::new();
    forgex_without_update_manager_entry(&mr);
    mr.set_json_file(
        "10.0.0.9",
        RELEASE_INFO_DIR,
        "release_info.json",
        forgex_release_info(),
    );
    let f = probe_host(&mr, &Host::new("10.0.0.9")).await.unwrap();
    assert_eq!(f["helix_installed"], json!(true));
    assert_eq!(f["helix_version"], json!("1.2.0-alpha.11"));
}

#[tokio::test]
async fn a_forgex_install_left_behind_on_a_printer_now_on_zmod_does_not_count() {
    let mr = FakeMoonraker::new();
    forgex_without_update_manager_entry(&mr);
    mr.set_objects_list("10.0.0.9", json!({"objects": ["zmod", "extruder"]}));
    mr.set_json_file(
        "10.0.0.9",
        RELEASE_INFO_DIR,
        "release_info.json",
        forgex_release_info(),
    );
    let f = probe_host(&mr, &Host::new("10.0.0.9")).await.unwrap();
    assert!(!f.contains_key("helix_installed"), "{f:?}");
    assert!(!f.contains_key("helix_version"), "{f:?}");
}

#[tokio::test]
async fn no_release_info_means_not_installed() {
    let mr = FakeMoonraker::new();
    forgex_without_update_manager_entry(&mr);
    let f = probe_host(&mr, &Host::new("10.0.0.9")).await.unwrap();
    assert!(!f.contains_key("helix_installed"));
    assert!(!f.contains_key("helix_version"));
}

#[tokio::test]
async fn another_projects_release_info_is_not_helixscreen() {
    let mr = FakeMoonraker::new();
    forgex_without_update_manager_entry(&mr);
    mr.set_json_file(
        "10.0.0.9",
        RELEASE_INFO_DIR,
        "release_info.json",
        json!({"project_name": "klipperscreen", "version": "v0.4.0"}),
    );
    let f = probe_host(&mr, &Host::new("10.0.0.9")).await.unwrap();
    assert!(!f.contains_key("helix_installed"));
}

/// The AD5X in the lab: Moonraker's `[update_manager helixscreen]` still points at an old
/// install's folder (v1.0.0), while the payload Forge-X runs is v1.1.0-rc.3.
#[tokio::test]
async fn the_installs_release_info_wins_over_a_stale_update_manager_entry() {
    let mr = FakeMoonraker::new();
    mr.set_printer_info("10.0.0.9", json!({"hostname": "ad5x"}));
    mr.set_update_status(
        "10.0.0.9",
        json!({"version_info": {"helixscreen": {"version": "v1.0.0", "remote_version": "v1.0.8"}}}),
    );
    mr.set_json_file(
        "10.0.0.9",
        RELEASE_INFO_DIR,
        "release_info.json",
        json!({"project_name": "helixscreen", "version": "v1.1.0-rc.3"}),
    );
    let f = probe_host(&mr, &Host::new("10.0.0.9")).await.unwrap();
    assert_eq!(f["helix_version"], json!("1.1.0-rc.3"));
    assert_eq!(f["helix_update_entry"], json!(true));
}

#[tokio::test]
async fn a_release_info_without_a_version_keeps_the_update_managers() {
    let mr = FakeMoonraker::new();
    mr.set_printer_info("10.0.0.9", json!({"hostname": "ad5x"}));
    mr.set_update_status(
        "10.0.0.9",
        json!({"version_info": {"helixscreen": {"version": "v1.0.3"}}}),
    );
    mr.set_json_file(
        "10.0.0.9",
        RELEASE_INFO_DIR,
        "release_info.json",
        json!({"project_name": "helixscreen"}),
    );
    let f = probe_host(&mr, &Host::new("10.0.0.9")).await.unwrap();
    assert_eq!(f["helix_version"], json!("v1.0.3"));
}

/// Z-Mod on the Creator 5 Pro with a beta-channel HelixScreen: install.sh wrote the update
/// manager entry commented out, and Z-Mod lists no services, so only variables.cfg says so.
fn zmod_beta_install(mr: &FakeMoonraker, display_off: &str, helix: &str) {
    mr.set_printer_info("10.0.0.7", json!({"hostname": "creator5"}));
    mr.set_update_status("10.0.0.7", json!({"version_info": {"klipper": {}}}));
    mr.set_text_file(
        "10.0.0.7",
        "config/mod_data",
        "variables.cfg",
        &format!("[Variables]\ndisplay_off = {display_off}\nhelix = {helix}\n"),
    );
}

#[tokio::test]
async fn zmods_helix_setting_shows_a_beta_install_with_its_version_unknown() {
    let mr = FakeMoonraker::new();
    zmod_beta_install(&mr, "1", "1");
    let f = probe_host(&mr, &Host::new("10.0.0.7")).await.unwrap();
    assert_eq!(f["helix_installed"], json!(true));
    assert_eq!(f["zmod_helix"], json!(true));
    assert!(!f.contains_key("helix_version"), "{f:?}");
    assert!(!f.contains_key("helix_update_entry"), "{f:?}");
}

#[tokio::test]
async fn zmod_showing_its_stock_screen_still_counts_an_install_that_helix_names() {
    // DISPLAY_ON brings the stock screen back and keeps `helix = 1`.
    for (display_off, helix) in [("1", "0"), ("0", "1")] {
        let mr = FakeMoonraker::new();
        zmod_beta_install(&mr, display_off, helix);
        let f = probe_host(&mr, &Host::new("10.0.0.7")).await.unwrap();
        assert_eq!(f.contains_key("helix_installed"), helix == "1", "{f:?}");
        assert_eq!(f["zmod_helix"], json!(false));
    }
}

mod typed_target {
    use helix_installer_core::discovery::sweep::{subnet_targets, Iface};
    use helix_installer_core::discovery::target::{parse_target, Refusal, Target, TargetError};
    use std::net::Ipv4Addr;

    fn net(a: [u8; 4], mask: [u8; 4]) -> Target {
        Target::Network(Iface {
            ip: Ipv4Addr::from(a),
            mask: Ipv4Addr::from(mask),
        })
    }

    #[test]
    fn both_network_forms_name_the_same_slash_24() {
        let want = net([192, 168, 30, 0], [255, 255, 255, 0]);
        assert_eq!(parse_target("192.168.30.0/24"), Ok(want.clone()));
        assert_eq!(parse_target(" 192.168.30.x "), Ok(want.clone()));
        assert_eq!(parse_target("192.168.30.X"), Ok(want.clone()));
        // A host inside the network names its network.
        assert_eq!(parse_target("192.168.30.77/24"), Ok(want));
    }

    #[test]
    fn smaller_private_networks_are_allowed() {
        assert_eq!(
            parse_target("10.1.2.128/25"),
            Ok(net([10, 1, 2, 128], [255, 255, 255, 128]))
        );
        let Ok(Target::Network(i)) = parse_target("172.16.5.0/30") else {
            panic!("a /30 is a network")
        };
        assert_eq!(subnet_targets(i).len(), 2);
    }

    #[test]
    fn a_plain_address_stays_an_address() {
        assert_eq!(
            parse_target("192.168.30.5"),
            Ok(Target::Address("192.168.30.5".parse().unwrap()))
        );
    }

    #[test]
    fn public_networks_are_refused() {
        for t in [
            "8.8.8.0/24",
            "1.1.1.x",
            "192.169.1.0/24",
            "169.254.1.0/24",
            "127.0.0.0/24",
        ] {
            assert_eq!(
                parse_target(t),
                Err(TargetError::Refused(Refusal::Public)),
                "{t}"
            );
        }
    }

    #[test]
    fn prefixes_shorter_than_a_slash_24_are_refused() {
        for t in [
            "192.168.0.0/16",
            "10.0.0.0/8",
            "192.168.30.0/23",
            "192.168.30.0/0",
        ] {
            assert_eq!(
                parse_target(t),
                Err(TargetError::Refused(Refusal::TooWide)),
                "{t}"
            );
        }
    }

    #[test]
    fn a_wide_public_range_is_refused_whichever_rule_it_breaks() {
        assert!(matches!(
            parse_target("8.0.0.0/8"),
            Err(TargetError::Refused(_))
        ));
    }

    #[test]
    fn anything_else_is_unreadable() {
        for t in [
            "",
            "printer.local",
            "192.168.30.0/",
            "192.168.30.0/abc",
            "192.168.30.0/31",
            "192.168.30.0/33",
            "192.168.x",
            "192.168.30.x/24",
            "192.168.30.*",
            "192.168.30.0/-1",
            "300.1.1.0/24",
        ] {
            assert_eq!(parse_target(t), Err(TargetError::Unreadable), "{t:?}");
        }
    }
}

#[tokio::test]
async fn a_typed_network_is_swept_for_moonraker_and_nothing_else() {
    use helix_installer_core::discovery::sweep::Iface;
    use helix_installer_core::discovery::sweep_network;
    use helix_installer_core::transport::fake::{
        FakeClock, FakeDrives, FakeFetch, FakeSerial, FakeSsh,
    };
    use helix_installer_core::transport::Env;
    use std::sync::Arc;

    let net = Arc::new(FakeNet::new());
    net.answer("192.168.30.254", 7125, None);
    net.answer("192.168.30.20", 22, None);
    net.answer("192.168.31.9", 7125, None);
    let mr = Arc::new(FakeMoonraker::new());
    mr.set_printer_info("192.168.30.254", json!({"hostname": "ad5x"}));
    mr.set_printer_info("192.168.31.9", json!({"hostname": "elsewhere"}));
    let env = Env {
        moonraker: mr,
        ssh: Arc::new(FakeSsh::new()),
        drives: Arc::new(FakeDrives::new()),
        fetch: Arc::new(FakeFetch::new()),
        clock: Arc::new(FakeClock::new()),
        net,
        serial: Arc::new(FakeSerial::new()),
    };
    let typed = Iface {
        ip: Ipv4Addr::new(192, 168, 30, 0),
        mask: Ipv4Addr::new(255, 255, 255, 0),
    };
    let found = sweep_network(
        &env,
        typed,
        std::time::Duration::from_secs(5),
        &Default::default(),
    )
    .await;
    let addrs: Vec<_> = found.iter().map(|c| c.host.addr.as_str()).collect();
    assert_eq!(addrs, ["192.168.30.254"]);
    assert_eq!(found[0].facts["klipper_hostname"], json!("ad5x"));
}

/// Answers every host's printer info after a moment, counting how many hosts are being asked
/// at once; everything else fails.
struct Crowded {
    asking: std::sync::atomic::AtomicUsize,
    most: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl helix_installer_core::transport::Moonraker for Crowded {
    async fn printer_info(&self, _: &Host) -> helix_installer_core::transport::Result<Value> {
        use std::sync::atomic::Ordering::SeqCst;
        let now = self.asking.fetch_add(1, SeqCst) + 1;
        self.most.fetch_max(now, SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        self.asking.fetch_sub(1, SeqCst);
        Ok(json!({"hostname": "printer"}))
    }
    async fn system_info(&self, _: &Host) -> helix_installer_core::transport::Result<Value> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn update_status(&self, _: &Host) -> helix_installer_core::transport::Result<Value> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn objects_list(&self, _: &Host) -> helix_installer_core::transport::Result<Value> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn proc_stats(&self, _: &Host) -> helix_installer_core::transport::Result<Value> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn json_file(
        &self,
        _: &Host,
        _: &str,
        _: &str,
    ) -> helix_installer_core::transport::Result<Value> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn text_file(
        &self,
        _: &Host,
        _: &str,
        _: &str,
    ) -> helix_installer_core::transport::Result<String> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn gcode(&self, _: &Host, _: &str) -> helix_installer_core::transport::Result<()> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn update_upgrade(
        &self,
        _: &Host,
        _: &str,
    ) -> helix_installer_core::transport::Result<()> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn delete_dir(&self, _: &Host, _: &str) -> helix_installer_core::transport::Result<()> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
    async fn get_json(&self, _: &Host, _: &str) -> helix_installer_core::transport::Result<Value> {
        Err(helix_installer_core::transport::TransportError::Http(404))
    }
}

#[tokio::test]
async fn a_crowded_network_is_asked_a_few_hosts_at_a_time_and_keeps_every_answer() {
    use helix_installer_core::discovery::{sweep_network, PROBE_HOSTS_AT_ONCE};
    use helix_installer_core::transport::fake::{
        FakeClock, FakeDrives, FakeFetch, FakeSerial, FakeSsh,
    };
    use helix_installer_core::transport::Env;
    use std::sync::atomic::Ordering::SeqCst;
    use std::sync::Arc;

    let net = Arc::new(FakeNet::new());
    for last in 1..=30 {
        net.answer(&format!("192.168.30.{last}"), 7125, None);
    }
    let mr = Arc::new(Crowded {
        asking: 0.into(),
        most: 0.into(),
    });
    let env = Env {
        moonraker: mr.clone(),
        ssh: Arc::new(FakeSsh::new()),
        drives: Arc::new(FakeDrives::new()),
        fetch: Arc::new(FakeFetch::new()),
        clock: Arc::new(FakeClock::new()),
        net,
        serial: Arc::new(FakeSerial::new()),
    };
    let typed = Iface {
        ip: Ipv4Addr::new(192, 168, 30, 0),
        mask: Ipv4Addr::new(255, 255, 255, 0),
    };
    let found = sweep_network(
        &env,
        typed,
        std::time::Duration::from_secs(5),
        &helix_installer_core::discovery::SearchProgress::default(),
    )
    .await;
    assert_eq!(found.len(), 30);
    assert_eq!(mr.most.load(SeqCst), PROBE_HOSTS_AT_ONCE);
}
