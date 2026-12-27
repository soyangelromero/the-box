//! Measures the engine with a 60 FPS video: it draws every other picture and
//! compares it with the real one.
//!
//! `the-box --smooth-bench video.y4m [folder for the pictures] [--thirds] [--pace] [-v]`
//!
//! With `--thirds`, it draws the first of every two missing in a row.

use std::io::Read;
use std::time::Instant;

use super::gpu::Engine;

/// `I915_FORMAT_MOD_Y_TILED`, the usual layout of decoded pictures.
const TILED: u64 = 0x0100_0000_0000_0002;

fn closeness(a: &[u8], b: &[u8]) -> f64 {
    let total: f64 = a
        .iter()
        .zip(b)
        .map(|(a, b)| f64::from(i32::from(*a) - i32::from(*b)).powi(2))
        .sum();
    10.0 * (255.0f64.powi(2) / (total / a.len() as f64).max(1e-3)).log10()
}

pub fn run(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("which video?")?;
    let folder = args.get(1);
    let mut file = std::io::BufReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?);
    let mut header = Vec::new();
    let mut byte = [0u8];
    while file.read_exact(&mut byte).is_ok() && byte[0] != b'\n' {
        header.push(byte[0]);
    }
    let header = String::from_utf8_lossy(&header).to_string();
    let number = |letter: char| {
        header
            .split(' ')
            .find_map(|part| part.strip_prefix(letter)?.parse::<u32>().ok())
    };
    let size = (number('W').ok_or("width")?, number('H').ok_or("height")?);
    let pixels = (size.0 * size.1) as usize;
    let mut next = || -> Option<(Vec<u8>, Vec<u8>)> {
        let mut raw = vec![0u8; 6 + pixels * 3 / 2];
        file.read_exact(&mut raw).ok()?;
        let (blue, red) = raw[6 + pixels..].split_at(pixels / 4);
        let chroma = blue.iter().zip(red).flat_map(|(b, r)| [*b, *r]).collect();
        raw.truncate(6 + pixels);
        raw.drain(..6);
        Some((raw, chroma))
    };
    let mut engine = Engine::new()?;
    println!("{} {}x{}", engine.renderer(), size.0, size.1);
    println!("in a hurry: {}", engine.is_hurried());
    if args.iter().any(|arg| arg == "--pace") {
        return pace(&mut engine, size, &mut next);
    }
    if let Some(at) = args.iter().position(|arg| arg == "--fill") {
        return fill(&mut engine, size, &mut next, &args[at + 1..]);
    }
    let mut first = next().ok_or("empty video")?;
    let frame = engine.upload(size, TILED, &first.0, &first.1)?;
    engine.push(&frame)?;
    let mut times = Vec::new();
    let mut scores = Vec::new();
    let mut index = 0;
    let thirds = args.iter().any(|arg| arg == "--thirds");
    let moment = if thirds { 1.0 / 3.0 } else { 0.5 };
    while let Some(middle) = next() {
        if thirds {
            let _ = next();
        }
        let Some(second) = next() else {
            break;
        };
        index += 1;
        let frame = engine.upload(size, TILED, &second.0, &second.1)?;
        let started = Instant::now();
        engine.push(&frame)?;
        let change = engine.change();
        let compared = started.elapsed();
        engine.follow()?;
        let left = engine.leftover();
        let drawn = engine.between(moment)?;
        times.push((compared.as_secs_f64(), started.elapsed().as_secs_f64()));
        let result = engine.download(&drawn)?;
        let blend: Vec<u8> = first
            .0
            .iter()
            .zip(&second.0)
            .map(|(a, b)| (u16::from(*a) + u16::from(*b)).div_ceil(2) as u8)
            .collect();
        let score = [
            closeness(&result.0, &middle.0),
            closeness(&blend, &middle.0),
            closeness(&first.0, &middle.0),
            closeness(&result.1, &middle.1),
        ];
        if args.iter().any(|arg| arg == "-v") {
            println!("{index:3} {score:.1?} {change:?} left={left:.2?}");
        }
        scores.push(score);
        if let Some(folder) = folder.filter(|folder| !folder.starts_with('-')) {
            for (name, (luma, chroma)) in [("ours", &result), ("real", &middle)] {
                let mut planar = luma.clone();
                planar.extend(chroma.iter().step_by(2));
                planar.extend(chroma.iter().skip(1).step_by(2));
                let path = format!("{folder}/{name}-{index:03}.yuv");
                std::fs::write(path, planar).map_err(|err| err.to_string())?;
            }
        }
        first = second;
        // About the rate of a game, so the card does not run at full speed.
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    let average = |pick: usize| scores.iter().map(|s| s[pick]).sum::<f64>() / scores.len() as f64;
    println!(
        "closeness to the real one: ours {:.2} dB, plain mix {:.2}, repeating {:.2}; colour {:.2}",
        average(0),
        average(1),
        average(2),
        average(3)
    );
    let mut totals: Vec<f64> = times.iter().map(|(_, all)| all * 1000.0).collect();
    totals.sort_by(f64::total_cmp);
    let compared = times.iter().map(|(some, _)| some).sum::<f64>() / times.len() as f64;
    println!(
        "time: compare {:.2} ms, all: median {:.2} ms, 95% {:.2}, worst {:.2}",
        compared * 1000.0,
        totals[totals.len() / 2],
        totals[totals.len() * 95 / 100],
        totals[totals.len() - 1]
    );
    Ok(())
}

type Planes = (Vec<u8>, Vec<u8>);

/// Draws what is missing in a video that has only the pictures of the game, and
/// writes them all, in grey and at half the size: `--fill out.raw lengths`,
/// with the length of each stretch without cuts.
fn fill(
    engine: &mut Engine,
    size: (u32, u32),
    next: &mut dyn FnMut() -> Option<Planes>,
    args: &[String],
) -> Result<(), String> {
    use std::io::Write;
    let [out, lengths, ..] = args else {
        return Err("--fill out.raw lengths".to_string());
    };
    let mut out =
        std::io::BufWriter::new(std::fs::File::create(out).map_err(|err| err.to_string())?);
    let width = size.0 as usize;
    let mut write = |luma: &[u8]| {
        let half: Vec<u8> = luma
            .chunks_exact(width * 2)
            .flat_map(|rows| {
                let (up, down) = rows.split_at(width);
                let (up, down) = (up.as_chunks::<2>().0, down.as_chunks::<2>().0);
                up.iter().zip(down).map(|(a, b)| {
                    let total: u16 = a.iter().chain(b).map(|pixel| u16::from(*pixel)).sum();
                    (total / 4) as u8
                })
            })
            .collect();
        out.write_all(&half).map_err(|err| err.to_string())
    };
    let folder = args.get(2);
    let mut index = 0;
    for length in lengths.split(' ').filter_map(|text| text.parse().ok()) {
        for place in 0..length {
            let picture = next().ok_or("short video")?;
            let frame = engine.upload(size, TILED, &picture.0, &picture.1)?;
            engine.push(&frame)?;
            if place > 0 {
                engine.change();
                engine.follow()?;
                let drawn = engine.between(0.5)?;
                let drawn = engine.download(&drawn)?;
                write(&drawn.0)?;
                if let Some(folder) = folder {
                    let mut planar = drawn.0;
                    planar.extend(drawn.1.iter().step_by(2));
                    planar.extend(drawn.1.iter().skip(1).step_by(2));
                    std::fs::write(format!("{folder}/{index:03}.yuv"), planar)
                        .map_err(|err| err.to_string())?;
                }
                index += 1;
            }
            write(&picture.0)?;
        }
    }
    Ok(())
}

/// How long it takes at the rhythm of a game: thirty times per second.
fn pace(
    engine: &mut Engine,
    size: (u32, u32),
    next: &mut dyn FnMut() -> Option<(Vec<u8>, Vec<u8>)>,
) -> Result<(), String> {
    let mut frames = Vec::new();
    while frames.len() < 8 {
        let (luma, chroma) = next().ok_or("short video")?;
        let _ = next();
        frames.push(engine.upload(size, TILED, &luma, &chroma)?);
    }
    let mut times = Vec::new();
    let mut at = Instant::now();
    // There and back again, so the movement never jumps.
    let order = (0..8).chain((1..7).rev()).cycle();
    for index in order.take(150) {
        at += std::time::Duration::from_micros(33_333);
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
        let started = Instant::now();
        engine.push(&frames[index])?;
        engine.change();
        if times.is_empty() {
            engine.push(&frames[index])?;
        }
        engine.follow()?;
        engine.between(1.0 / 3.0)?;
        engine.between(2.0 / 3.0)?;
        times.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    times.drain(..45);
    times.sort_by(f64::total_cmp);
    println!(
        "at 30 FPS: median {:.2} ms, 95% {:.2}, worst {:.2}",
        times[times.len() / 2],
        times[times.len() * 95 / 100],
        times[times.len() - 1]
    );
    Ok(())
}
