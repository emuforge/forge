//! **Keeps the screen awake for a while**, as a game does while it runs, and then lets it sleep
//! again: a check of `forge_app::awake` on a desktop, without a window.
//!
//! ```sh
//! cargo run -p forge-app --example awake -- 10
//! # meanwhile, on KDE Plasma:
//! busctl --user call org.freedesktop.PowerManagement /org/freedesktop/PowerManagement/Inhibit \
//!     org.freedesktop.PowerManagement.Inhibit HasInhibit
//! ```

fn main() {
    forge_app::logger::init(log::LevelFilter::Debug);
    let seconds: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    let mut awake =
        forge_app::awake::Awake::new("forge-app", "Checking that the screen stays awake");
    awake.set(true);
    println!("awake for {seconds} s");
    std::thread::sleep(std::time::Duration::from_secs(seconds));
    awake.set(false);
    // The thread that talks to the desktop lets go before the program ends.
    std::thread::sleep(std::time::Duration::from_millis(500));
    println!("asleep again");
}
