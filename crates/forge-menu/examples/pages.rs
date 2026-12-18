//! Draws the menu's pages into PPM files, to look at: `cargo run --example pages -- FOLDER`.

use forge_menu::canvas::Canvas;
use forge_menu::{Control, Item, Menu, Press, Row, Slot, Values};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;

const ITEMS: [Item; 9] = [
    ("Resume", Row::Resume),
    ("Save states", Row::Slots),
    ("Controls", Row::Controls),
    ("Fullscreen", Row::Setting(0, Values::Toggle)),
    ("Aspect", Row::Setting(1, Values::Choice(&["TV", "Square", "Stretch"]))),
    ("Show FPS", Row::Setting(2, Values::Toggle)),
    ("Volume", Row::Setting(3, Values::Range(0, 100, 5, "%"))),
    ("Reset game", Row::Ask(0, "Reset the game?")),
    ("Quit", Row::Ask(1, "Quit?")),
];

fn main() -> std::io::Result<()> {
    let folder = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    use Press::{Down, Right, Select};
    let pages: [(&str, &[Press]); 6] = [
        ("main", &[Down, Down, Down, Down, Down, Down]),
        ("ask", &[Down, Down, Down, Down, Down, Down, Down, Down, Select, Right]),
        ("slots", &[Down, Select]),
        ("controls", &[Down, Down, Down, Select, Down]),
        ("listen", &[Down, Down, Down, Select, Right, Select]),
        ("hints", &[Down, Down, Select]),
    ];
    for (name, presses) in pages {
        let mut menu = Menu::new("emulator", &ITEMS, &[0, 1, 1, 60]);
        menu.set_status([
            ("Title", "A game with a long name (USA) (Rev 1)".into()),
            ("Board", "a board".into()),
        ]);
        menu.set_fps(60);
        let control = |name: &str, pad: &str, key: &str| Control {
            name: name.into(),
            is: [pad.into(), key.into()],
        };
        menu.set_controls(vec![
            control("A", "east", "KeyX"),
            control("B", "south", "KeyZ"),
            control("Select", "select", "Backspace"),
            control("Start", "start", "Enter NumpadEnter"),
            control("Up", "up", "ArrowUp"),
            control("Down", "down", "ArrowDown"),
            control("Left", "left", "ArrowLeft"),
            control("Right", "right", "ArrowRight"),
        ]);
        let picture: Vec<u8> =
            (0..32 * 30).flat_map(|i| [i as u8, (i / 4) as u8, 90, 255]).collect();
        menu.set_slots(
            std::array::from_fn(|i| {
                (i < 2)
                    .then(|| Slot { when: "5 min ago".into(), picture: (32, 30, picture.clone()) })
            }),
            "Kept until the emulator is closed",
        );
        let hint = |is: &str, does: &str| (is.to_owned(), does.to_owned());
        menu.set_hints(vec![
            hint("Left stick", "steer"),
            hint("R2 or A", "gas"),
            hint("L2 or B", "brake"),
            hint("R1 / L1", "gear up / down"),
            hint("X", "turbo"),
            hint("Select", "coin"),
            hint("Start", "start"),
        ]);
        menu.open();
        presses.iter().for_each(|&press| {
            menu.press(press);
        });
        let mut pixels = vec![0; (WIDTH * HEIGHT * 4) as usize];
        if let Some(mut canvas) = Canvas::new(&mut pixels, WIDTH, HEIGHT) {
            menu.render(&mut canvas);
        }
        // Over a grey game.
        for p in pixels.as_chunks_mut::<4>().0 {
            let alpha = u32::from(p[3]);
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * alpha + 150 * (255 - alpha)) / 255) as u8;
            }
        }
        let mut file = format!("P6\n{WIDTH} {HEIGHT}\n255\n").into_bytes();
        file.extend(pixels.as_chunks::<4>().0.iter().flat_map(|p| &p[..3]));
        std::fs::write(format!("{folder}/{name}.ppm"), file)?;
    }
    Ok(())
}
