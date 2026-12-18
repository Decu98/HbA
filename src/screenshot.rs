//! `hba screenshot`: renders any page of the real UI to a PNG with Slint's software renderer.
//! No window is opened, so it works headless (CI, MCP, AI design feedback loops).
//! Limits: the software renderer draws no backdrop blur, so glass looks translucent but not blurred.

use crate::{build_ui, Prefs};
use anyhow::{anyhow, bail, Context, Result};
use hba::{db, i18n};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::ComponentHandle;
use std::{cell::Cell, path::PathBuf, rc::Rc, time::Duration};

pub const USAGE: &str = "usage: hba screenshot --out FILE.png [--page dashboard|ledger|budget|recurring|benchmarks|reports|settings] \
[--theme dark|light] [--lang en|pl|de|es|fr|uk] [--glass on|off] [--strength 0-100] [--size 1320x860] \
[--scale 1.0] [--open date-picker] [--sample]";

pub const PAGES: &[&str] = &[
    "dashboard",
    "ledger",
    "budget",
    "recurring",
    "benchmarks",
    "reports",
    "settings",
];

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    // Fake clock: we jump it forward so every animation has finished before the frame is drawn.
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

struct Options {
    out: PathBuf,
    page: String,
    theme: Option<i32>,
    lang: Option<String>,
    glass: Option<bool>,
    strength: Option<f32>,
    width: u32,
    height: u32,
    scale: f32,
    open: Option<String>,
    sample: bool,
}

fn parse(args: &[String]) -> Result<Options> {
    let mut o = Options {
        out: PathBuf::new(),
        page: "dashboard".into(),
        theme: None,
        lang: None,
        glass: None,
        strength: None,
        width: 1320,
        height: 860,
        scale: 1.0,
        open: None,
        sample: false,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .with_context(|| format!("{flag} needs a value\n{USAGE}"))
        };
        match flag.as_str() {
            "--out" => o.out = value()?.into(),
            "--page" => o.page = value()?.clone(),
            "--theme" => {
                o.theme = Some(match value()?.as_str() {
                    "light" => 1,
                    "dark" => 2,
                    other => bail!("unknown theme '{other}'"),
                })
            }
            "--lang" => o.lang = Some(value()?.clone()),
            "--glass" => o.glass = Some(value()? != "off"),
            "--strength" => o.strength = Some(value()?.parse::<f32>()? / 100.0),
            "--size" => {
                let v = value()?;
                let (w, h) = v
                    .split_once('x')
                    .context("--size must look like 1320x860")?;
                (o.width, o.height) = (w.parse()?, h.parse()?);
            }
            "--scale" => o.scale = value()?.parse()?,
            "--open" => o.open = Some(value()?.clone()),
            "--sample" => o.sample = true,
            other => bail!("unknown option '{other}'\n{USAGE}"),
        }
    }
    if o.out.as_os_str().is_empty() {
        bail!("--out is required\n{USAGE}");
    }
    if !PAGES.contains(&o.page.as_str()) {
        bail!("unknown page '{}'; one of {PAGES:?}", o.page);
    }
    if !(320..=4000).contains(&o.width)
        || !(240..=4000).contains(&o.height)
        || !(0.5..=4.0).contains(&o.scale)
    {
        bail!("size must be 320-4000 x 240-4000 and scale 0.5-4");
    }
    Ok(o)
}

pub fn run(args: Vec<String>) -> Result<()> {
    let o = parse(&args)?;
    // --sample renders demo data from a throwaway folder; the real budget is never touched.
    let sample_dir = o
        .sample
        .then(|| std::env::temp_dir().join(format!("hba-sample-{}", std::process::id())));
    if let Some(dir) = &sample_dir {
        let _ = std::fs::remove_dir_all(dir);
        std::env::set_var("HBA_DATA_DIR", dir);
    }
    let result = render(&o);
    if let Some(dir) = &sample_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}

fn render(o: &Options) -> Result<()> {
    let conn = db::open_default()?;
    if o.sample {
        hba::demo::seed(&conn, hba::dates::today())?;
    }
    let mut prefs = Prefs::load(&conn)?;
    if let Some(theme) = o.theme {
        prefs.theme = theme;
    }
    if let Some(lang) = &o.lang {
        anyhow::ensure!(
            i18n::LANGUAGES.iter().any(|(c, _)| c == lang),
            "unknown language '{lang}'"
        );
        prefs.language = lang.clone();
    }
    if let Some(glass) = o.glass {
        prefs.glass = glass;
    }
    if let Some(strength) = o.strength {
        prefs.strength = strength.clamp(0.0, 1.0);
    }

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .map_err(|e| anyhow!("cannot start the headless renderer: {e:?}"))?;

    let (ui, _app, _watcher) = build_ui(conn, &prefs)?;
    ui.set_page(o.page.as_str().into());
    ui.set_debug_open(o.open.clone().unwrap_or_default().into());
    let (pw, ph) = (
        (o.width as f32 * o.scale) as u32,
        (o.height as f32 * o.scale) as u32,
    );
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: o.scale,
        });
    window.set_size(slint::PhysicalSize::new(pw, ph));
    ui.show()?;
    for _ in 0..4 {
        clock.set(clock.get() + Duration::from_secs(2));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
    }

    let mut pixels = vec![slint::Rgb8Pixel::default(); (pw * ph) as usize];
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, pw as usize);
    });
    ui.hide()?;

    if let Some(dir) = o.out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let file =
        std::fs::File::create(&o.out).with_context(|| format!("writing {}", o.out.display()))?;
    let mut png = png::Encoder::new(std::io::BufWriter::new(file), pw, ph);
    png.set_color(png::ColorType::Rgb);
    png.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    png.write_header()?.write_image_data(&bytes)?;
    println!("{} {pw}x{ph}", o.out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn parses_and_validates() {
        let o = parse(&args(
            "--out a.png --page ledger --theme light --size 800x600 --strength 40 --sample",
        ))
        .unwrap();
        assert_eq!(
            (o.page.as_str(), o.theme, o.width, o.height, o.sample),
            ("ledger", Some(1), 800, 600, true)
        );
        assert!((o.strength.unwrap() - 0.4).abs() < 1e-6);
        assert!(parse(&args("--page ledger")).is_err(), "--out required");
        assert!(parse(&args("--out a.png --page nope")).is_err());
        assert!(parse(&args("--out a.png --size 10x10")).is_err());
        assert!(parse(&args("--out a.png --bogus")).is_err());
    }
}
