#!/usr/bin/env bash
# Writes the hashes of what xbemu's own menu draws, which forge-menu's test compares with:
#   tools/menu-parity.sh XBEMU > crates/forge-menu/xbemu.txt
# XBEMU is a checkout of xbemu. The pages, and their order, are those of the test in
# crates/forge-menu/src/render.rs. Only when xbemu's menu is meant to change is this run again.
set -euo pipefail
xbemu=$(cd "${1:?give a checkout of xbemu}" && pwd)
work=$(mktemp -d)
mkdir "$work/src"
cat >"$work/Cargo.toml" <<TOML
[package]
name = "menu-parity"
version = "0.0.0"
edition = "2024"
[dependencies]
xb-menu = { path = "$xbemu/crates/xb-menu" }
xb-types = { path = "$xbemu/crates/xb-types" }
[workspace]
TOML
cat >"$work/src/main.rs" <<'RS'
use std::time::Duration;
use xb_menu::{Canvas, Capabilities, Menu, Picture, SlotRow, Status, draw_hud};
use xb_types::pad::{PadState, analog, button};
use xb_types::settings::Settings;

fn hash(pixels: &[u8]) -> u64 {
    pixels.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn main() {
    let digital = |buttons| PadState { buttons, ..PadState::default() };
    let (up, down) = (digital(button::DPAD_UP), digital(button::DPAD_DOWN));
    let right = digital(button::DPAD_RIGHT);
    let mut select = PadState::default();
    select.analog[analog::A] = 255;
    let pages: [&[PadState]; 5] =
        [&[], &[down, right], &[up, select], &[up, select, right], &[up, up, up, select]];
    let rgba: Vec<u8> = (0..64 * 48).flat_map(|i| [i as u8, 90, 7, 255]).collect();
    for (width, height) in [(640, 480), (854, 480), (1280, 960)] {
        let mut pixels = vec![9; (width * height * 4) as usize];
        for presses in pages {
            let mut menu = Menu::new(Settings::default(), Capabilities::default());
            let status =
                Status { cpu_backend: "KVM", gpu: "", title: "Halo", game: "draws 4:3", fps: 60.0 };
            menu.set_status(&status);
            menu.set_slots(&[SlotRow { used: true, label: "5 min ago" }]);
            menu.open();
            for &pad in presses {
                for pad in [pad, PadState::default()] {
                    menu.update(Duration::from_millis(16), &[pad]);
                }
            }
            let picture = menu.shown_slot().map(|_| Picture { width: 64, height: 48, rgba: &rgba });
            menu.render_with(&mut Canvas::new(&mut pixels, width, height).unwrap(), picture);
            println!("{:016x}", hash(&pixels));
        }
        draw_hud(&mut Canvas::new(&mut pixels, width, height).unwrap(), "60 FPS");
        println!("{:016x}", hash(&pixels));
    }
}
RS
echo "# What xbemu's menu draws, at $(git -C "$xbemu" log -1 --format=%h -- crates/xb-menu) (tools/menu-parity.sh)."
echo '# For 640x480, 854x480 and 1280x960: opened, a changed value, a question, its other answer, the'
echo '# savestates, and the frame rate.'
cargo run -q --manifest-path "$work/Cargo.toml"
