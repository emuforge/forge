//! Assembles an MCS-48 program: `mcs48-asm SOURCE OUTPUT [FROM [TO]]` writes the bytes from FROM
//! (default 0) up to TO (default: the last byte written), in hexadecimal with `$` or `0x`.
use std::process::ExitCode;

fn number(text: &str) -> Option<usize> {
    let hex = text.strip_prefix('$').or_else(|| text.strip_prefix("0x"));
    match hex {
        Some(h) => usize::from_str_radix(h, 16).ok(),
        None => text.parse().ok(),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(source), Some(output)) = (args.first(), args.get(1)) else {
        eprintln!("use: mcs48-asm SOURCE OUTPUT [FROM [TO]]");
        return ExitCode::FAILURE;
    };
    let text = match std::fs::read_to_string(source) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{source}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let image = match forge_mcs48::asm::assemble(&text) {
        Ok(i) => i,
        Err(errors) => {
            for e in errors {
                eprintln!("{source}:{e}");
            }
            return ExitCode::FAILURE;
        }
    };
    let from = args.get(2).and_then(|a| number(a)).unwrap_or(0);
    let to = args.get(3).and_then(|a| number(a)).unwrap_or(image.bytes.len());
    let mut bytes = image.bytes;
    bytes.resize(bytes.len().max(to), 0);
    if let Err(e) = std::fs::write(output, &bytes[from..to]) {
        eprintln!("{output}: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
