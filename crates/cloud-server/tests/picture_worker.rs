//! The picture conversion worker with the built `cloud-server` binary (`cloud_server::pictures::worker`): the S3
//! security review's slow SVG is killed at the deadline and its slot comes back, an 8192 by 8192 JPEG converts under
//! the limits, a refused input keeps its status, and the child sets its limits and reads only stdin.
//!
//! The library's own tests convert in their own process (`Worker::InProcess`): their binary is the test harness. These
//! run the real child, so they need the binary that Cargo builds for integration tests.
//!
//! The JPEG fixtures are 8192 by 8192 grey, progressive (the most memory for the decoder: it keeps every coefficient),
//! RGB with 4:4:4 sampling and CMYK, made with ImageMagick and stored zlib-compressed (about 1 KB each):
//!
//! ```text
//! magick -size 8192x8192 xc:"#808080" -type TrueColor -sampling-factor 1x1 -interlace JPEG -quality 50 rgb.jpg
//! magick -size 8192x8192 xc:"#808080" -colorspace CMYK -interlace JPEG -quality 50 cmyk.jpg
//! ```

use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use bytes::Bytes;
use cloud_server::{
    ApiError,
    pictures::{
        CONVERSION_SLOT_WAIT, CONVERSION_TIMEOUT, ConversionSlots, SourceType, Worker,
        worker::{self, COMMAND},
    },
};

fn program() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cloud-server"))
}

fn slots(total: usize) -> ConversionSlots {
    ConversionSlots::new(total, CONVERSION_SLOT_WAIT, CONVERSION_TIMEOUT)
        .with_worker(Worker::Process(program()))
}

/// The review's slowest small input: 50 `feMorphology` of radius 20 on one rect, 1.5 KB, minutes of CPU.
fn slow_svg() -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><filter id="f">{}</filter><rect width="100" height="100" filter="url(#f)"/></svg>"#,
        r#"<feMorphology radius="20"/>"#.repeat(50)
    )
}

fn fixture(name: &str) -> Bytes {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let compressed = std::fs::read(&path).unwrap();
    Bytes::from(fdeflate::decompress_to_vec(&compressed).unwrap())
}

#[tokio::test]
async fn a_slow_svg_is_killed_at_the_deadline_and_its_slot_comes_back() {
    let slots = slots(1);
    let svg = Bytes::from(slow_svg());
    assert!(svg.len() < 2000);
    let started = Instant::now();
    let conversion = slots.convert(SourceType::Svg, svg, None);
    let watch = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        slots.available()
    };
    let (result, busy) = tokio::join!(conversion, watch);
    let elapsed = started.elapsed();
    assert_eq!(busy, 0, "the slot is held while the child runs");
    assert!(
        matches!(result, Err(ApiError::PicturesInvalid)),
        "{result:?}"
    );
    assert!(
        elapsed >= Duration::from_secs(9) && elapsed < Duration::from_secs(11),
        "{elapsed:?}"
    );
    // The child is gone by the time the answer comes, and so is its hold on the slot.
    assert_eq!(slots.available(), 1);
}

#[tokio::test]
async fn a_dropped_request_keeps_the_slot_until_its_child_is_killed() {
    let slots = slots(1);
    let svg = Bytes::from(slow_svg());
    let started = Instant::now();
    // The client goes away after a second.
    let gave_up = tokio::time::timeout(
        Duration::from_secs(1),
        slots.convert(SourceType::Svg, svg, None),
    )
    .await;
    assert!(gave_up.is_err());
    assert_eq!(slots.available(), 0, "the child still runs");
    while slots.available() == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(12),
            "the slot never came back"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(started.elapsed() >= Duration::from_secs(9));
}

/// Needs an optimized binary: a debug build decodes and scales 64 million pixels far slower than the child's 10 s of
/// CPU time (it is killed by `SIGXCPU`, which is the limit working). Run it with
/// `cargo test --release -p cloud-server --test picture_worker`.
#[tokio::test]
#[cfg_attr(
    debug_assertions,
    ignore = "needs an optimized build: cargo test --release -p cloud-server --test picture_worker"
)]
async fn an_8192_pixel_progressive_jpeg_converts_under_the_limits() {
    let slots = slots(2);
    for name in [
        "gray-8192-progressive.jpg.zlib",
        "gray-8192-progressive-cmyk.jpg.zlib",
    ] {
        let jpeg = fixture(name);
        let started = Instant::now();
        let converted = slots
            .convert(SourceType::Jpeg, jpeg, None)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let sizes: Vec<u32> = converted
            .files
            .iter()
            .map(|(size, _)| size.as_px())
            .collect();
        assert_eq!(sizes, [64, 128, 256, 512], "{name}");
        let (_, largest) = converted.files.last().unwrap();
        let decoded = image::load_from_memory_with_format(largest, image::ImageFormat::WebP)
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (512, 512));
        let [r, g, b, a] = decoded.get_pixel(256, 256).0;
        assert!(
            (110..=146).contains(&r) && r.abs_diff(g) < 8 && r.abs_diff(b) < 8 && a == 255,
            "{name}: {:?}",
            [r, g, b, a]
        );
        eprintln!("{name}: {:?}", started.elapsed());
    }
    assert_eq!(slots.available(), 2);
}

#[tokio::test]
async fn a_refused_input_keeps_its_status_through_the_worker() {
    let slots = slots(2);
    // A DOCTYPE: invalid. PNG bytes declared as JPEG cannot reach the child (the route checks first), but the child
    // checks again and says so.
    let doctype = Bytes::from(format!("<!DOCTYPE svg>{}", "<svg/>"));
    assert!(matches!(
        slots.convert(SourceType::Svg, doctype, None).await,
        Err(ApiError::PicturesInvalid)
    ));
    let png = Bytes::from_static(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR");
    assert!(matches!(
        slots.convert(SourceType::Jpeg, png, None).await,
        Err(ApiError::PicturesUnsupportedType)
    ));
    // The use bomb of the review: refused at once.
    let mut bomb = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><path id="l0" d="M0 0 L100 100 L0 100 Z"/>"#,
    );
    for level in 1..=4 {
        bomb.push_str(&format!(r#"<g id="l{level}">"#));
        bomb.push_str(&format!(r##"<use href="#l{}"/>"##, level - 1).repeat(20));
        bomb.push_str("</g>");
    }
    bomb.push_str(r##"</defs><use href="#l4"/></svg>"##);
    let started = Instant::now();
    assert!(matches!(
        slots
            .convert(SourceType::Svg, Bytes::from(bomb), None)
            .await,
        Err(ApiError::PicturesInvalid)
    ));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(slots.available(), 2);
}

#[test]
fn the_child_sets_its_limits_and_reads_only_stdin() {
    let mut child = Command::new(program())
        .arg(COMMAND)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It waits for its request with its limits set.
    let row = |text: &str, name: &str| -> Vec<String> {
        text.lines()
            .find(|line| line.starts_with(name))
            .map(|line| {
                line[name.len()..]
                    .split_whitespace()
                    .take(2)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let started = Instant::now();
    // The CPU limit is the last one it sets.
    let text = loop {
        let text = std::fs::read_to_string(format!("/proc/{}/limits", child.id())).unwrap();
        if row(&text, "Max cpu time") == ["10", "11"] || started.elapsed() > Duration::from_secs(5)
        {
            break text;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let row = |name: &str| row(&text, name);
    assert_eq!(row("Max cpu time"), ["10", "11"]);
    assert_eq!(
        row("Max address space"),
        [
            worker::ADDRESS_SPACE_BYTES.to_string(),
            worker::ADDRESS_SPACE_BYTES.to_string()
        ]
    );
    assert_eq!(row("Max open files"), ["8", "8"]);
    assert_eq!(row("Max core file size"), ["0", "0"]);
    assert_eq!(row("Max file size"), ["0", "0"]);

    // A request that is not one: exit status 2, nothing on stdout, the reason on stderr.
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"not a request at all, but long enough")
        .unwrap();
    drop(stdin);
    let mut stdout = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(2), "{stderr}");
    assert!(stdout.is_empty());
    assert!(stderr.contains("cannot read the request"), "{stderr}");
}
