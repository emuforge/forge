//! Compares a port with its base, on the person's own games: what is in memory after each frame,
//! pictures, sound and speed. It knows no console. Games are only read.
//!
//! What it finds about another project is for whoever works on the port. It is not published.

mod compare;
mod retro;
mod run;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use compare::{Memory, Pictures};
use run::{Core, Done, Job};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "\
usage: forge-bench COMMAND --config FILE --games FOLDER --work FOLDER [options] [NAME...]

  lockstep   memory after each frame, and some pictures, in every game
             --out FILE is needed, and holds the results
  first      the first bytes of memory that differ in each game of --out FILE
  sound      how alike the sound is
  speed      time for each frame, as base, port, port, base, on one CPU

  NAME...            the starts of games' names; sound and speed need them
  --frames N         how many frames (default 1500)
  --warmup N         how many before those are not timed (default 1000, for speed)
  --jobs N           how many games at once (default: half of the CPUs)
  --cpu N            the CPU for speed (default 4)

The config is JSON: {\"kind\": \"nes\", \"script\": FILE, \"base\": CORE, \"port\": CORE}, where
a CORE is {\"core\": FILE, \"options\": {NAME: VALUE}}. Its files are beside it. `kind` is the
end of the games' names, and the script says which buttons are held.

--work is for saves and what is compared. It cannot be in the folder of games, which is only read.
";

/// What is compared: the port, and the base that it is a port of.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// The end of the games' names, such as `nes`.
    kind: String,
    script: Option<PathBuf>,
    base: Core,
    port: Core,
}

struct Options {
    config: Config,
    games: PathBuf,
    work: PathBuf,
    out: Option<PathBuf>,
    names: Vec<String>,
    frames: u32,
    warmup: u32,
    jobs: usize,
    cpu: usize,
}

/// What was found in one game.
#[derive(Debug, Deserialize, Serialize)]
struct Found {
    name: String,
    #[serde(flatten)]
    result: Outcome,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Compared { memory: Memory, pictures: Pictures },
    Error(String),
}

fn options(mut args: impl Iterator<Item = String>) -> Res<Options> {
    let (mut config, mut games, mut work, mut out) = (None, None, None, None);
    let mut names = Vec::new();
    let (mut frames, mut warmup, mut cpu) = (1500, 1000, 4);
    let mut jobs = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--config" => config = Some(PathBuf::from(value()?)),
            "--games" => games = Some(PathBuf::from(value()?)),
            "--work" => work = Some(PathBuf::from(value()?)),
            "--out" => out = Some(PathBuf::from(value()?)),
            "--frames" => frames = value()?.parse()?,
            "--warmup" => warmup = value()?.parse()?,
            "--jobs" => jobs = value()?.parse::<usize>()?.max(1),
            "--cpu" => cpu = value()?.parse()?,
            _ if arg.starts_with("--") => return Err(format!("there is no option {arg}").into()),
            _ => names.push(arg),
        }
    }
    let path = config.ok_or("--config is needed")?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut config: Config =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let beside = path.parent().unwrap_or(Path::new("."));
    config.base.core = beside.join(&config.base.core);
    config.port.core = beside.join(&config.port.core);
    config.script = config.script.map(|script| beside.join(script));
    let games = games.ok_or("--games is needed")?.canonicalize()?;
    let work = work.ok_or("--work is needed")?;
    // This is checked before anything is made there.
    let mut there = std::path::absolute(&work)?;
    while !there.exists() && there.pop() {}
    if there.canonicalize()?.starts_with(&games) {
        return Err("--work cannot be in the folder of games".into());
    }
    std::fs::create_dir_all(&work)?;
    if frames == 0 {
        return Err("--frames is at least 1".into());
    }
    Ok(Options { config, games, work, out, names, frames, warmup, jobs, cpu })
}

/// The games that were asked for. None is an error: a drive can be missing, and a run of no
/// games has to say so and must not replace results.
fn games(o: &Options) -> Res<Vec<(String, PathBuf)>> {
    let mut games = Vec::new();
    for entry in std::fs::read_dir(&o.games)? {
        let path = entry?.path();
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let kind = path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        let wanted = o.names.is_empty() || o.names.iter().any(|start| name.starts_with(start));
        if wanted && (kind == "zip" || kind == o.config.kind.to_ascii_lowercase()) {
            games.push((name, path));
        }
    }
    games.sort();
    if games.is_empty() {
        return Err(format!("no such games in {}: is its drive mounted?", o.games.display()).into());
    }
    Ok(games)
}

/// A run of one of the two, with a folder of its own for the core's saves, which is new.
fn job(o: &Options, core: &Core, which: &str, game: &Path, number: usize) -> Job {
    let folder = o.work.join(format!("{}-{number}-{which}", std::process::id()));
    Job {
        core: core.core.clone(),
        options: core.options.clone().into_iter().collect(),
        game: game.to_owned(),
        kind: o.config.kind.clone(),
        data: folder,
        script: o.config.script.clone(),
        frames: o.frames,
        ..Job::default()
    }
}

/// Does a run in a process of its own, so that a crash is one game's result and not the end.
fn start(job: &Job, cpu: Option<usize>) -> Res<Done> {
    let this = std::env::current_exe()?;
    let mut command = match cpu {
        Some(cpu) => {
            let mut pinned = Command::new("taskset");
            pinned.arg("-c").arg(cpu.to_string()).arg(this);
            pinned
        }
        None => Command::new(this),
    };
    let output = command.arg("run").arg(serde_json::to_string(job)?).output()?;
    // The saves in this folder were this run's alone. What is compared is beside it.
    let _ = std::fs::remove_dir_all(&job.data);
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr);
        let last = text.lines().last().unwrap_or("it said nothing");
        return Err(format!("{}: {last}", output.status).into());
    }
    // A core can print something too.
    let text = String::from_utf8_lossy(&output.stdout);
    let last = text.lines().last().unwrap_or_default();
    Ok(serde_json::from_str(last)?)
}

/// Reads a file that a run wrote for this comparison, and removes it.
fn take(path: &Path) -> Res<Vec<u8>> {
    let data = std::fs::read(path)?;
    std::fs::remove_file(path)?;
    Ok(data)
}

/// Runs both with a game, with one thing that each writes to a file, and takes both files. It
/// also gives how many samples of sound each makes in a second.
fn both(
    o: &Options,
    game: &Path,
    number: usize,
    set: impl Fn(&mut Job, PathBuf),
) -> Res<([Vec<u8>; 2], [f64; 2])> {
    let (mut files, mut rates) = (Vec::new(), [0.0; 2]);
    for (rate, (which, core)) in
        rates.iter_mut().zip([("base", &o.config.base), ("port", &o.config.port)])
    {
        let mut job = job(o, core, which, game, number);
        let path = job.data.with_extension("out");
        set(&mut job, path.clone());
        *rate = start(&job, None).map_err(|e| format!("the {which}: {e}"))?.sample_rate;
        files.push(take(&path)?);
    }
    let port = files.pop().unwrap_or_default();
    Ok(([files.pop().unwrap_or_default(), port], rates))
}

fn lockstep_one(o: &Options, game: &Path, number: usize) -> Res<(Memory, Pictures)> {
    let mut logs = Vec::new();
    for (which, core) in [("base", &o.config.base), ("port", &o.config.port)] {
        let mut job = job(o, core, which, game, number);
        let (memory, pictures) =
            (job.data.with_extension("memory"), job.data.with_extension("pictures"));
        job.memory_log = Some(memory.clone());
        job.pictures = Some(pictures.clone());
        job.pictures_every = 60;
        let ran = start(&job, None).map_err(|e| format!("the {which}: {e}"));
        let files = (take(&memory), take(&pictures));
        ran?;
        logs.push((files.0?, files.1?));
    }
    let (base, port) = (&logs[0], &logs[1]);
    Ok((compare::memory(&base.0, &port.0)?, compare::pictures(&base.1, &port.1)?))
}

fn lockstep(o: &Options) -> Res<()> {
    let out = o.out.as_ref().ok_or("--out is needed")?;
    let games = games(o)?;
    let next = AtomicUsize::new(0);
    let mut found: Vec<Found> = std::thread::scope(|scope| {
        let work = || {
            let mut found = Vec::new();
            loop {
                let number = next.fetch_add(1, Ordering::Relaxed);
                let Some((name, path)) = games.get(number) else { return found };
                let result = match lockstep_one(o, path, number) {
                    Ok((memory, pictures)) => Outcome::Compared { memory, pictures },
                    Err(e) => Outcome::Error(e.to_string()),
                };
                found.push(Found { name: name.clone(), result });
            }
        };
        let threads: Vec<_> = (0..o.jobs).map(|_| scope.spawn(work)).collect();
        threads.into_iter().flat_map(|t| t.join().expect("a worker does not panic")).collect()
    });
    found.sort_by(|a, b| a.name.cmp(&b.name));
    // The results are whole, or still the last ones.
    let new = out.with_extension("new");
    std::fs::write(&new, serde_json::to_string_pretty(&found)?)?;
    std::fs::rename(&new, out)?;
    summary(&found);
    Ok(())
}

fn summary(found: &[Found]) {
    let (mut same, mut frames, mut errors, mut pictures) = (0, 0, 0, 0);
    let mut differ = Vec::new();
    let mut still = Vec::new();
    for f in found {
        match &f.result {
            Outcome::Error(_) => errors += 1,
            Outcome::Compared { memory: m, pictures: p } => {
                if m.distinct < 10 {
                    still.push(f.name.as_str());
                }
                match m.first {
                    Some(first) => differ.push((first, m, &f.name)),
                    None => {
                        same += 1;
                        frames += m.frames;
                        pictures += usize::from(p.same == p.count);
                        if p.same != p.count {
                            println!(
                                "pictures differ: {} of {}, at least {:.4} alike: {}",
                                p.count - p.same,
                                p.count,
                                p.lowest,
                                f.name
                            );
                        }
                    }
                }
            }
        }
    }
    differ.sort_by_key(|d| d.0);
    for (first, m, name) in &differ {
        let end = if m.same_at_end { "the same at the end" } else { "different at the end" };
        println!("memory differs from frame {first}, in {} frames, {end}: {name}", m.differing);
    }
    for f in found {
        if let Outcome::Error(e) = &f.result {
            println!("error: {}: {e}", f.name);
        }
    }
    if !still.is_empty() {
        println!("memory hardly changes, so these may not have run: {}", still.join(", "));
    }
    println!(
        "{} games: memory is the same in {same} ({frames} frames; every picture too in \
         {pictures}), different in {}, errors in {errors}",
        found.len(),
        differ.len()
    );
}

fn first(o: &Options) -> Res<()> {
    let path = o.out.as_ref().ok_or("--out is needed: the results of lockstep")?;
    let found: Vec<Found> = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let games = games(o)?;
    for (number, (name, game)) in games.iter().enumerate() {
        let result = found.iter().find(|f| f.name == *name).map(|f| &f.result);
        let Some(Outcome::Compared { memory: Memory { first: Some(first), .. }, .. }) = result
        else {
            continue;
        };
        println!("{name}");
        for frames in [*first as u32 + 1, *first as u32 + 2] {
            let ([base, port], _) = both(o, game, number, |job, path| {
                job.frames = frames;
                job.memory = Some(path);
            })?;
            let differ: Vec<_> =
                (0..base.len().min(port.len())).filter(|&i| base[i] != port[i]).collect();
            let shown: Vec<_> = differ
                .iter()
                .take(10)
                .map(|&i| format!("${i:04x}: base {:02x}, port {:02x}", base[i], port[i]))
                .collect();
            println!("  after {frames} frames, {} differ. {}", differ.len(), shown.join("; "));
        }
    }
    Ok(())
}

/// Sound is compared sample by sample, which says nothing when each lasts for another time.
fn same_rate([base, port]: [f64; 2]) -> Res<()> {
    if (base - port).abs() < 0.5 {
        return Ok(());
    }
    Err(format!(
        "the base makes {base} samples of sound a second, and the port {port}: they cannot be \
         compared until one of them is resampled to the other's rate"
    )
    .into())
}

fn sound(o: &Options) -> Res<()> {
    if o.names.is_empty() {
        return Err("name the games".into());
    }
    for (number, (name, game)) in games(o)?.iter().enumerate() {
        let ([base, port], rates) = both(o, game, number, |job, path| job.sound = Some(path))?;
        same_rate(rates)?;
        let s = compare::sound(&base, &port);
        println!(
            "{name}: correlation {:.5}, {:.2}% within 1 of {}, first difference {:?}, \
             loudness {:.0} and {:.0}",
            s.correlation,
            s.same * 100.0,
            s.length,
            s.first,
            s.loudness[0],
            s.loudness[1]
        );
    }
    Ok(())
}

/// What can change how fast the machine is. It goes with every time.
fn machine(cpu: usize) -> String {
    let read = |path: String| {
        std::fs::read_to_string(path).map_or("unknown".into(), |text| text.trim().to_owned())
    };
    let folder = "/sys/devices/system/cpu";
    let load = read("/proc/loadavg".into());
    format!(
        "CPU {cpu}, governor {}, boost {}, load {}",
        read(format!("{folder}/cpu{cpu}/cpufreq/scaling_governor")),
        read(format!("{folder}/cpufreq/boost")),
        load.split(' ').next().unwrap_or_default(),
    )
}

fn median(mut times: Vec<f64>) -> f64 {
    times.sort_by(f64::total_cmp);
    let middle = times.len() / 2;
    if times.len().is_multiple_of(2) {
        f64::midpoint(times[middle - 1], times[middle])
    } else {
        times[middle]
    }
}

fn speed(o: &Options) -> Res<()> {
    if o.names.is_empty() {
        return Err("name the games, and always the same ones".into());
    }
    println!("{}", machine(o.cpu));
    let mut logs = Vec::new();
    for (number, (name, game)) in games(o)?.iter().enumerate() {
        let mut times = [Vec::new(), Vec::new()];
        // Base, port, port, base, twice: what changes slowly falls on both alike.
        for which in [0, 1, 1, 0, 0, 1, 1, 0] {
            let core = [&o.config.base, &o.config.port][which];
            let mut job = job(o, core, ["base", "port"][which], game, number);
            job.warmup = o.warmup;
            times[which].push(start(&job, Some(o.cpu))?.us_per_frame);
        }
        // How much the same build differs from itself. A smaller difference means nothing.
        let noise = times.iter().map(|times| {
            let (low, high) =
                times.iter().fold((f64::MAX, 0.0_f64), |(l, h), &t| (l.min(t), h.max(t)));
            high / low - 1.0
        });
        let noise = noise.fold(0.0, f64::max);
        let [base, port] = times.map(median);
        println!(
            "{name}: base {base:.1}, port {port:.1} us a frame, ratio {:.3}, noise {:.1}%",
            port / base,
            noise * 100.0
        );
        logs.push((port / base).ln());
    }
    let mean = (logs.iter().sum::<f64>() / logs.len() as f64).exp();
    println!("{} games: ratio {mean:.3} (geometric mean; below 1, the port is faster)", logs.len());
    println!("{}", machine(o.cpu));
    Ok(())
}

fn command() -> Res<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    match command.as_str() {
        // What `start` calls.
        "run" => {
            let job: Job = serde_json::from_str(&args.next().ok_or("a job is needed")?)?;
            println!("{}", serde_json::to_string(&run::run(&job)?)?);
            Ok(())
        }
        "lockstep" => lockstep(&options(args)?),
        "first" => first(&options(args)?),
        "sound" => sound(&options(args)?),
        "speed" => speed(&options(args)?),
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match command() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("forge-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("forge-bench-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// Tests run side by side, so each has folders of its own: `test` is in their names.
    fn with(test: &str, games: &Path, work: &Path) -> Res<Options> {
        let config = folder(&format!("{test}-config")).join("bench.json");
        let core = r#"{"core": "none.so"}"#;
        let text = format!(r#"{{"kind": "nes", "base": {core}, "port": {core}}}"#);
        std::fs::write(&config, text)?;
        let args = [("--config", &*config), ("--games", games), ("--work", work)];
        options(args.iter().flat_map(|(name, path)| [(*name).into(), path.display().to_string()]))
    }

    #[test]
    fn nothing_is_written_in_the_folder_of_games() {
        let games = folder("only-read");
        let work = games.join("a/b");
        assert!(with("only-read", &games, &work).is_err());
        assert!(!games.join("a").exists());
        assert!(with("only-read", &games, &folder("only-read-work")).is_ok());
    }

    #[test]
    fn a_run_of_no_games_is_an_error_and_keeps_the_last_results() {
        let out = folder("out").join("results.json");
        std::fs::write(&out, "the last ones").unwrap();
        let mut o = with("empty", &folder("empty"), &folder("empty-work")).unwrap();
        o.out = Some(out.clone());
        assert!(lockstep(&o).unwrap_err().to_string().contains("mounted"));
        assert_eq!(std::fs::read_to_string(out).unwrap(), "the last ones");
    }

    #[test]
    fn the_median_is_in_the_middle() {
        assert_eq!((median(vec![9.0, 1.0, 2.0]), median(vec![4.0, 1.0, 2.0, 9.0])), (2.0, 3.0));
    }

    #[test]
    fn sound_with_different_rates_is_not_compared() {
        assert!(same_rate([48_000.0, 48_000.1]).is_ok());
        assert!(same_rate([48_000.0, 53_267.0]).is_err());
    }
}
