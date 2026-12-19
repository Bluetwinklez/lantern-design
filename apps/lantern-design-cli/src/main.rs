// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Headless Lantern Design.
//!
//! ```text
//! lantern-design-cli run [--in FILE.ldesign|FILE.idml | --sample] [--cmd ID[=JSON]]... [--page N] [--scale S] [--pdf-options JSON] [--outline-text] [--export OUT.png|.jpg|.pdf|.ldesign|.idml|.epub|.pptx|.html|.rtf|.txt] [--all-pages DIR]
//!                                      # --page, --scale, --pdf-options and --outline-text apply to the exports that follow them
//!                                      # .rtf and .txt use the text target or, with none, the longest story
//! lantern-design-cli commands [FILTER]   # list commands (JSON), optionally only ids/labels/menus containing FILTER
//! lantern-design-cli describe ID          # one command: label, menu, shortcut, parameters
//! lantern-design-cli script [FILE|-] [--in FILE | --sample] [--connect PORT|HOST:PORT] [--allow-remote] [--save OUT] [--export OUT] [--keep-going]
//!                                      # run a command script (crates/engine/src/script.rs): `$N.path` references
//! lantern-design-cli app [--port PORT|HOST:PORT] [--allow-remote] COMMAND [JSON]   # run a command in the running app (lantern-design --control PORT)
//! lantern-design-cli app [--port PORT|HOST:PORT] [--allow-remote] --method METHOD [JSON]   # any control-channel method (ui.screenshot, ui.render, …)
//! lantern-design-cli mcp [--connect PORT|HOST:PORT] [--allow-remote] [--sample] [--automation-read-root DIR]... [--automation-write-root DIR]... [--unrestricted]
//!                                      # MCP server over stdio (docs/mcp.md); the roots confine the files it reads and writes
//! lantern-design-cli perf [--pages N] [--frames N] [--chars N] [--images N] [--runs N] [--strict]  # budgets on a synthetic stress document
//! lantern-design-cli bench FILE [--runs N]  # the same measurements on one document
//! lantern-design-cli validate-pdf FILE.pdf [--standard x4|x1a|ua] [--ua]   # the built-in PDF/X-4 or PDF/X-1a checks (default:
//!                                      # the file's own GTS_PDFXVersion), or the PDF/UA-1 checks with --ua
//! lantern-design-cli thumbnail FILE.ldesign OUT.png [SIZE]   # the file's first-page preview, fitted to SIZE
//!                                      # (the freedesktop thumbnailer for Linux file managers)
//! lantern-design-cli links                   # Releases, GitHub, issues and Lantern links
//! lantern-design-cli --version               # print the version
//! ```
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
use std::{io::Read, process::ExitCode};

/// `println!` that ends the program quietly when stdout is closed (`lantern-design-cli commands |
/// head`) instead of panicking with "failed printing to stdout: Broken pipe (os error 32)".
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        if let Err(e) = writeln!(std::io::stdout(), $($arg)*) {
            $crate::stdout_failed(e);
        }
    }};
}

mod automation_args;
mod perf;

use lantern_design_engine::{EngineError, Session};
use serde_json::{Value, json};

/// The usage block. Shared by `--help` (stdout, success) and an unknown command (stderr, failure).
const USAGE: &str = "usage: lantern-design-cli run [--in FILE | --sample] [--cmd ID[=JSON]]... [--page N] [--scale S] [--pdf-options JSON] [--outline-text] [--export OUT] [--all-pages DIR]\n         (--page, --scale, --pdf-options and --outline-text apply to the exports that follow them)\n       lantern-design-cli commands [FILTER]\n       lantern-design-cli describe COMMAND\n       lantern-design-cli script [FILE|-] [--in FILE | --sample] [--connect PORT|HOST:PORT] [--allow-remote] [--save OUT] [--export OUT] [--keep-going]\n       lantern-design-cli app [--port PORT|HOST:PORT] [--allow-remote] COMMAND [JSON] | --method METHOD [JSON]\n       lantern-design-cli mcp [--connect PORT|HOST:PORT] [--allow-remote] [--sample] [--automation-read-root DIR]... [--automation-write-root DIR]... [--unrestricted]\n         Control connections are loopback-only unless --allow-remote is given.\n         Headless MCP reads and writes within the working directory by default.\n         The roots confine every file the agent's commands read (open, placed images, data sources, libraries) and\n         write (save, export, package) to those folders, links followed. Each may be given more than once; a kind\n         left out grants none of its access.\n         --unrestricted permits file access outside the working directory and conflicts with explicit roots.\n         Root flags and --unrestricted apply to headless MCP and conflict with --connect.\n       lantern-design-cli perf [--pages N] [--frames N] [--chars N] [--images N] [--runs N] [--strict]\n       lantern-design-cli bench FILE [--runs N]\n       lantern-design-cli validate-pdf FILE.pdf [--standard x4|x1a|ua] [--ua]  # built-in PDF/X checks (including visible unembedded fonts; the standard defaults to the file's own), or PDF/UA-1 with --ua\n       lantern-design-cli thumbnail FILE.ldesign OUT.png [SIZE]  # the saved first-page preview, at most SIZE px\n       lantern-design-cli links\n       lantern-design-cli --version";

/// `script --help`: the script syntax, otherwise only in `describe script.run` and docs/agents.md.
const SCRIPT_HELP: &str = r#"usage: lantern-design-cli script [FILE|-] [--in FILE | --sample] [--connect PORT|HOST:PORT] [--allow-remote] [--save OUT] [--export OUT] [--keep-going]

Runs a command script from FILE (stdin when FILE is `-` or missing), headless or, with
--connect PORT, in the running app (lantern-design --control PORT).
Control connections are loopback-only unless --allow-remote is given.

Script text, one step per line:
  command.id {"param": 1}     also `command.id={json}`, or `command.id` alone
  {"command": "command.id", "params": {...}}   JSON lines, or a JSON array of them
  # comment, // comment       skipped, like blank lines
  UTF-8 with or without a byte order mark; LF or CRLF line endings.

References to earlier results (in string parameters):
  "$N.path"     the value at `path` in the result of step N. N is the 0-based step index:
                comments and blank lines are not steps. `$last` is the previous step.
                Paths go through result fields and array indices: "$1.story", "$3.ids.0".
  "${N.path}"   inside a longer string, replaced by the value's text: "Frame ${0.id}".
  Any other string starting with `$` stays as written ("$1-$2", "$5 off").
  "$$"          a literal `$` anywhere: "$$1" passes `$1` (a GREP group), "$${0.id}" passes `${0.id}`.

Text parameters: "\n" starts a new paragraph, "\u2028" is a forced line break, "\t" a tab.
"\u000b" (Word's line break, Chr(11)) is read as a forced line break too.
Most commands ignore parameters they do not know instead of rejecting them: check names
with `lantern-design-cli describe COMMAND`.

Options:
  --in FILE / --sample   open a document (.ldesign, .designcraft, .dcdoc or .idml) or the sample first
  --save OUT             save as .ldesign after the script succeeds
  --export OUT           export after the script succeeds (.pdf, .idml, .epub, .pptx, .png, .jpg); repeatable
  --keep-going           run every step, recording failures as {"error": ...} results

Prints {"completed": n, "results": [...]}, plus failedIndex / failedCommand / error and a
non-zero exit when a step fails."#;

/// The links line under the usage block.
fn usage_footer() -> String {
    format!(
        "\nLinks: {}  ·  {}  ·  {}",
        lantern_design_engine::links::APP_PAGE,
        lantern_design_engine::links::GITHUB,
        lantern_design_engine::links::ISSUES
    )
}

/// stdout went away. A reader that stopped early (a closed pipe) ends the program quietly, as
/// ripgrep does; any other write error is reported.
fn stdout_failed(e: std::io::Error) -> ! {
    if e.kind() == std::io::ErrorKind::BrokenPipe {
        std::process::exit(0);
    }
    eprintln!("lantern-design-cli: can't write to stdout: {e}");
    std::process::exit(1);
}

/// Options whose value is a path, and so can be written `./-name` when it starts with `-`, the
/// shell's own way out. None of them has an `--opt=value` form (the automation roots, parsed in
/// [`automation_args`], do and say so themselves).
const PATH_OPTIONS: [&str; 4] = ["--in", "--export", "--all-pages", "--save"];

/// An option's value, refusing the next token when it is another option: `--export --scale` used
/// to write a file called `--scale`.
fn value(a: &str, next: Option<&String>) -> Result<String, String> {
    match next {
        None => Err(format!("{a} needs a value")),
        Some(v) if !can_be_value(v) => {
            // The way out is worth offering only where the value could be such a name.
            let out = if PATH_OPTIONS.contains(&a) { format!("; if you did mean that name, write `./{v}`") } else { String::new() };
            Err(format!("{a} needs a value and `{v}` is another option{out}"))
        }
        Some(v) => Ok(v.clone()),
    }
}

/// Whether a token can be an option's value. A negative number can; anything else that starts
/// with `-` is another option. `-inf` and `-nan` parse as numbers too, so a bad `--scale` still
/// reaches the check that reports it rather than being called an option.
fn can_be_value(v: &str) -> bool {
    !(v.starts_with('-') && v.len() > 1 && v.parse::<f64>().is_err())
}

/// Whether `sub` is a subcommand [`USAGE`] lists. Read from the usage text rather than written
/// out again, so a subcommand added there cannot be missing here.
fn is_subcommand(sub: &str) -> bool {
    !sub.starts_with('-') && USAGE.lines().any(|line| usage_subcommand(line) == Some(sub))
}

/// The subcommand a `USAGE` line introduces, if it introduces one.
fn usage_subcommand(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix("usage: lantern-design-cli ")
        .or_else(|| trimmed.strip_prefix("lantern-design-cli "))
        .and_then(|rest| rest.split_whitespace().next())
}

/// The usage lines for one subcommand, for `<sub> --help`. Each line of [`USAGE`] names its
/// subcommand, and the indented lines after it belong to it.
fn usage_for(sub: &str) -> String {
    let mut out = Vec::new();
    let mut keep = false;
    for line in USAGE.lines() {
        if let Some(named) = usage_subcommand(line) {
            keep = named == sub;
        }
        if keep {
            out.push(line);
        }
    }
    if out.is_empty() { USAGE.to_string() } else { out.join("\n") }
}

fn main() -> ExitCode {
    // `std::env::args` panics on an argument that is not UTF-8 ("called `Result::unwrap()` on an
    // `Err` value"), which a Latin-1 file name on Linux or macOS is. Such a name cannot be passed
    // through to the engine, whose paths are `str`, so it is a usage error here rather than a
    // crash (lantern-photo#1108).
    let mut args: Vec<String> = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(a) => args.push(a),
            Err(bad) => {
                eprintln!("lantern-design-cli: `{}` is not valid UTF-8, so it cannot be used as an argument", bad.to_string_lossy());
                return ExitCode::FAILURE;
            }
        }
    }
    // The Launcher's nightly-v1 profile is a desktop-only contract. Never let its arguments fall
    // through to the CLI's directory and credential discovery (which would read the stable
    // profile), and answer before any subcommand parses them. A file name after `--` is a file.
    if args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "--launch-profile" || arg == "--profile-root" || arg.starts_with("--launch-profile=") || arg.starts_with("--profile-root="))
    {
        eprintln!("lantern-design-cli: nightly-v1 is supported only by the Lantern Design desktop launcher protocol");
        return ExitCode::from(2);
    }
    // `<sub> --help` asks about that subcommand, which every parser but `script`'s read as an
    // unknown option (lantern-photo#423). It goes to stdout and succeeds, as `--help` does.
    //
    // Only for a subcommand that exists. Without that, `lantern-design-cli typo --help` printed the
    // whole usage and *succeeded*, so a misspelled command was an error on its own and not an
    // error with `--help` after it -- and a script checking the exit status would carry on
    // (noted in review). An unknown one now falls through to the dispatch, which fails as it
    // does for `typo` alone.
    if let Some(sub) = args.first().map(String::as_str)
        && !matches!(sub, "--help" | "-h" | "help" | "script")
        && is_subcommand(sub)
        && args[1..].iter().any(|a| a == "--help" || a == "-h")
    {
        outln!("{}", usage_for(sub));
        return ExitCode::SUCCESS;
    }
    match args.first().map(String::as_str) {
        Some("--version" | "-V" | "version") => {
            outln!("lantern-design-cli {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("run") => report(run(&args[1..])),
        Some("commands") => report(commands(args.get(1).map(String::as_str))),
        Some("describe") => report(describe(args.get(1).map(String::as_str))),
        Some("script") => report(script(&args[1..])),
        Some("app") => report(app(&args[1..])),
        Some("mcp") => report(mcp(&args[1..])),
        Some("perf") => report(perf::perf(&args[1..])),
        Some("bench") => report(perf::bench(&args[1..])),
        Some("validate-pdf") => report(validate_pdf(args.get(1..).unwrap_or_default())),
        Some("thumbnail") => report(thumbnail(&args[1..])),
        Some("links") => {
            use lantern_design_engine::links::{APP_PAGE, GITHUB, ISSUES, WEBSITE};
            outln!("Releases  {APP_PAGE}\nGitHub    {GITHUB}\nIssues    {ISSUES}\nLantern   {WEBSITE}");
            ExitCode::SUCCESS
        }
        // Asking for help is not an error: it goes to stdout and succeeds. An unknown command
        // still prints the same usage to stderr and fails.
        Some("--help" | "-h" | "help") => {
            outln!("{USAGE}");
            outln!("{}", usage_footer());
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            eprintln!("{}", usage_footer());
            ExitCode::FAILURE
        }
    }
}

fn report(r: Result<(), String>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lantern-design-cli: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_json(encoded: serde_json::Result<String>) -> Result<(), String> {
    let text = encoded.map_err(|e| format!("cannot serialize JSON output: {e}"))?;
    outln!("{text}");
    Ok(())
}

const MAX_PDF_BYTES: u64 = 256 << 20;
const MAX_SCRIPT_BYTES: u64 = 16 << 20;

fn read_bounded(reader: impl Read, source: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes).map_err(|e| format!("{source}: {e}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{source}: input exceeds the limit of {limit} bytes"));
    }
    Ok(bytes)
}

fn read_bounded_file(path: &str, limit: u64) -> Result<Vec<u8>, String> {
    let file = lantern_design_engine::io::open(path).map_err(|e| format!("{path}: {e}"))?;
    if file.metadata().map_err(|e| format!("{path}: {e}"))?.len() > limit {
        return Err(format!("{path}: input exceeds the limit of {limit} bytes"));
    }
    read_bounded(file, path, limit)
}

/// Whether a `--standard` value names PDF/UA-1 (`ua`, `pdfua`, `ua1`, `PDF/UA-1`).
fn is_pdfua(standard: &str) -> bool {
    let k: String = standard.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    matches!(k.as_str(), "ua" | "ua1" | "pdfua" | "pdfua1")
}

fn validate_pdf(args: &[String]) -> Result<(), String> {
    const USAGE: &str = "usage: lantern-design-cli validate-pdf FILE.pdf [--standard x4|x1a|ua] [--ua]";
    let mut path = None;
    let mut standard = None;
    let mut ua = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--standard" => {
                let value = it.next().ok_or(USAGE)?.as_str();
                if is_pdfua(value) {
                    ua = true;
                } else {
                    standard = Some(value);
                }
            }
            "--ua" => ua = true,
            p if path.is_none() => path = Some(p),
            _ => return Err(USAGE.into()),
        }
    }
    let path = path.ok_or(USAGE)?;
    if ua && standard.is_some() {
        return Err(USAGE.into());
    }
    let bytes = read_bounded_file(path, MAX_PDF_BYTES)?;
    if !bytes.starts_with(b"%PDF-") {
        return Err(format!("{path}: not a PDF (missing %PDF- header)"));
    }
    let (name, issues) = if ua {
        ("PDF/UA-1", lantern_design_pdf::check_pdfua(&bytes))
    } else {
        let bytes = std::sync::Arc::new(bytes);
        let standard = match standard.map(lantern_design_pdf::Standard::parse) {
            Some(Some(s)) => s,
            Some(None) => return Err(USAGE.into()),
            None if lantern_design_pdf::pdfx_version_shared(&bytes).is_some_and(|v| v.starts_with("PDF/X-1:")) => lantern_design_pdf::Standard::PdfX1a,
            None => lantern_design_pdf::Standard::PdfX4,
        };
        match standard {
            lantern_design_pdf::Standard::PdfX1a => ("PDF/X-1a:2003", lantern_design_pdf::check_pdfx1a(&bytes)),
            lantern_design_pdf::Standard::PdfX4 => ("PDF/X-4", lantern_design_pdf::check_pdfx4_shared(&bytes)),
            _ => return Err(USAGE.into()),
        }
    };
    let (warnings, issues): (Vec<String>, Vec<String>) = issues.into_iter().partition(|i| i.starts_with("warning: "));
    let warnings: Vec<&str> = warnings.iter().map(|w| w.trim_start_matches("warning: ")).collect();
    let valid = issues.is_empty();
    let report = json!({"path": path, "standard": name, "valid": valid, "issues": issues, "warnings": warnings});
    print_json(serde_json::to_string_pretty(&report))?;
    if valid { Ok(()) } else { Err(format!("{path} failed {name} validation")) }
}

/// `thumbnail FILE OUT [SIZE]`: the first-page preview saved in a `.ldesign` file, as a PNG
/// whose longer side is at most SIZE pixels (never enlarged). It is the freedesktop thumbnailer
/// (`packaging/linux/io.github.bluetwinklez.lantern-design.thumbnailer`), so it only reads the preview: a file
/// without one fails, and the file manager keeps the file type's icon.
fn thumbnail(args: &[String]) -> Result<(), String> {
    const USAGE: &str = "usage: lantern-design-cli thumbnail FILE.ldesign OUT.png [SIZE]";
    let [input, out, rest @ ..] = args else { return Err(USAGE.into()) };
    let size = match rest {
        [] => None,
        [s] => Some(s.parse::<u32>().ok().filter(|s| *s > 0).ok_or_else(|| format!("bad SIZE `{s}`: expected a positive number of pixels"))?),
        _ => return Err(USAGE.into()),
    };
    if names_the_same_file(input.as_ref(), out.as_ref()) {
        return Err(format!("{out} is the document {input}: the thumbnail would replace it"));
    }
    let file = std::fs::File::open(input).map_err(|e| format!("{input}: {e}"))?;
    let preview = lantern_design_format::read_preview(std::io::BufReader::new(file))
        .ok_or_else(|| format!("{input} has no preview (a Lantern Design file saved before they had one, or not a Lantern Design file)"))?;
    let png = fit_png(preview, size).map_err(|e| format!("{input}: the preview can't be read: {e}"))?;
    lantern_design_engine::atomic::write_atomic(std::path::Path::new(out), &png).map_err(|e| format!("{out}: {e}"))
}

/// Whether `out` is the file `input` names: the same path, a symlink to it or, on Unix, a hard
/// link (the same device and inode). An `out` that doesn't exist yet can't be the input.
fn names_the_same_file(input: &std::path::Path, out: &std::path::Path) -> bool {
    let (Ok(a), Ok(b)) = (std::fs::canonicalize(input), std::fs::canonicalize(out)) else { return false };
    if a == b {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(a), Ok(b)) = (std::fs::metadata(&a), std::fs::metadata(&b)) {
            return (a.dev(), a.ino()) == (b.dev(), b.ino());
        }
    }
    false
}

/// `png` with its longer side brought down to `size`. A picture already that small is returned
/// as it is; it is decoded anyway, so a broken one is an error rather than an unreadable thumbnail.
fn fit_png(png: Vec<u8>, size: Option<u32>) -> Result<Vec<u8>, String> {
    // The preview comes from the file: it may claim any size.
    let info = lantern_image_codecs::inspect_raster(&png).map_err(|e| e.to_string())?.ok_or("invalid PNG preview")?;
    if info.width > 4096 || info.height > 4096 {
        return Err("preview is larger than 4096 pixels".into());
    }
    let decoded = lantern_image_codecs::decode(&png).map_err(|e| e.to_string())?;
    let Some(size) = size.filter(|s| decoded.width().max(decoded.height()) > *s) else { return Ok(png) };
    let rgba = image::RgbaImage::from_raw(decoded.width(), decoded.height(), decoded.to_rgba8()).ok_or("invalid PNG pixel data")?;
    let resized = image::DynamicImage::ImageRgba8(rgba).resize(size, size, image::imageops::FilterType::Triangle).to_rgba8();
    let encoded = lantern_image_codecs::Image::from_u8(resized.width(), resized.height(), lantern_image_codecs::ChannelLayout::Rgba, resized.into_raw())
        .map_err(|e| e.to_string())?;
    lantern_image_codecs::encode(&encoded, lantern_image_codecs::Format::Png, &Default::default()).map_err(|e| e.to_string())
}

/// `mcp` (headless, in-process engine) or `mcp --connect PORT|HOST:PORT` (drive a running app
/// started with `lantern-design --control PORT`). JSON-RPC on stdin/stdout; logs on stderr.
fn mcp(args: &[String]) -> Result<(), String> {
    use lantern_design_engine::file_access::{self, AutomationRoots};
    use lantern_design_mcp::{Backend, Headless, Remote, Server, control_addr};
    let mut connect: Option<String> = None;
    let mut allow_remote = false;
    let mut unrestricted = false;
    let mut sample = false;
    let mut roots_args = automation_args::AutomationArgs::default();
    let mut it = args.iter().cloned();
    while let Some(a) = it.next() {
        if roots_args.consume(&a, &mut it)? {
            continue;
        }
        match a.as_str() {
            "--connect" => connect = Some(value(&a, it.next().as_ref())?),
            "--allow-remote" => allow_remote = true,
            "--unrestricted" => unrestricted = true,
            "--sample" => sample = true,
            other => {
                return Err(format!("unknown mcp option `{other}`\n{}", usage_for("mcp")));
            }
        }
    }
    let read: Vec<&std::path::Path> = roots_args.read_roots.iter().map(std::path::PathBuf::as_path).collect();
    let write: Vec<&std::path::Path> = roots_args.write_roots.iter().map(std::path::PathBuf::as_path).collect();
    let has_roots = !read.is_empty() || !write.is_empty();
    if has_roots && connect.is_some() {
        return Err("--automation-read-root and --automation-write-root confine the in-process server; a running app is not confined by them, \
so drop --connect (or use --connect without the roots)"
            .into());
    }
    if unrestricted && (has_roots || connect.is_some()) {
        return Err("--unrestricted is for headless MCP and conflicts with explicit automation roots and --connect".into());
    }
    let backend: Box<dyn Backend> = match connect {
        Some(c) => {
            let addr = control_addr(&c);
            Box::new(
                Remote::connect_with_remote(&addr, allow_remote)
                    .map_err(|e| format!("cannot connect to the Lantern Design app at {addr}: {e} (start it with `lantern-design --control PORT`)"))?,
            )
        }
        None => {
            let roots = if !has_roots && !unrestricted {
                let cwd = std::path::Path::new(".");
                AutomationRoots::new(&[cwd], &[cwd])?
            } else {
                AutomationRoots::new(&read, &write)?
            };
            let mut h = Headless::with_document();
            // `--sample` is the operator's own choice, made before the roots come into force.
            if sample {
                h.session.execute("file.newSample", &json!({})).map_err(|e| e.to_string())?;
            }
            if let Some(roots) = roots {
                // Every thread of this process, not only the server's: nothing reaches past the roots.
                file_access::confine_process(roots.clone());
                eprintln!("lantern-design-cli: files confined: {}", roots.describe());
                h = h.with_automation_roots(Some(roots));
            }
            Box::new(h)
        }
    };
    eprintln!("lantern-design-cli: MCP server on stdio ({})", backend.describe());
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    Server::new(backend).serve(stdin.lock(), stdout.lock()).map_err(|e| e.to_string())
}

/// The first export option with no `--export` or `--all-pages` after it.
/// They apply to the exports that follow them, so one after the last export would do nothing.
fn option_after_last_export(args: &[String]) -> Option<&str> {
    let mut unused = None;
    let mut it = args.iter().peekable();
    // A value is skipped only where the next token can be one. Taking it whatever it is read
    // `--scale --export out.png` as --scale applied to no export, so a missing value was
    // reported as the order of the options -- and "put it before its --export" is advice for a
    // list that already does that (lantern-photo#7071).
    while let Some(a) = it.next() {
        let is_opt = matches!(a.as_str(), "--page" | "--scale" | "--pdf-options" | "--export" | "--all-pages" | "--in" | "--cmd");
        match a.as_str() {
            "--page" | "--scale" | "--pdf-options" | "--outline-text" => unused = unused.or(Some(a.as_str())),
            "--export" | "--all-pages" => unused = None,
            _ => {}
        }
        if is_opt {
            match it.peek() {
                Some(v) if can_be_value(v.as_str()) => {
                    it.next();
                }
                // The option has no value. That is what is wrong with the line, so this check
                // stands aside and lets `value()` say so: reporting the order instead advised
                // moving an option that is already where it belongs (lantern-photo#7071).
                _ => return None,
            }
        }
    }
    unused
}

/// What `--export OUT` writes. The extension of `OUT` picks it, in any case.
enum Export {
    /// A page as PNG or JPEG.
    Image,
    Pdf,
    /// The document itself.
    Document,
    /// Editable PowerPoint slides.
    Pptx,
    /// What this command writes to a `path`.
    Command(&'static str),
}

impl Export {
    /// A name with another extension is an error: it used to get a PNG of the page. One with no
    /// extension still does (`--export /dev/stdout`).
    fn of(out: &str) -> Result<Self, String> {
        let ext = std::path::Path::new(out).extension().and_then(std::ffi::OsStr::to_str).map(str::to_lowercase);
        Ok(match ext.as_deref() {
            None | Some("png" | "jpg" | "jpeg") => Export::Image,
            Some("pdf") => Export::Pdf,
            Some(ext) if lantern_design_engine::cmd::is_native_extension(ext) => Export::Document,
            Some("idml") => Export::Command("file.exportIdml"),
            Some("epub") => Export::Command("file.exportEpub"),
            Some("pptx") => Export::Pptx,
            Some("html" | "htm") => Export::Command("file.exportHtml"),
            // The story being edited or of the selected frame.
            Some("rtf" | "txt") => Export::Command("file.exportText"),
            Some(_) => {
                return Err(format!("--export {out}: unknown file type (.png, .jpg, .pdf, .ldesign, .idml, .epub, .pptx, .html, .rtf, .txt)"));
            }
        })
    }
}

/// Every option that takes a value has one, checked before anything runs. Found later, a missing
/// value is reported only after the exports before it have been written -- and `run --export
/// first.png --scale --export second.png` would then have overwritten an existing `first.png` on
/// an invocation that fails (noted in review).
fn values_present(args: &[String]) -> Result<(), String> {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if !matches!(a.as_str(), "--in" | "--cmd" | "--export" | "--all-pages" | "--page" | "--scale" | "--pdf-options") {
            continue;
        }
        value(a, args.get(i))?;
        // Step over the value, so one that looks like an option is not checked as one.
        i += 1;
    }
    Ok(())
}

fn check_new_page_count(id: &str, params: &Value) -> Result<(), String> {
    if id == "file.new"
        && let Some(pages) = params.get("pages").filter(|v| !v.is_null())
        && !pages.as_u64().is_some_and(|n| (1..=9999).contains(&n))
    {
        return Err(format!("{id}: pages must be an integer from 1 to 9999 (got {pages})"));
    }
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    // Before the order check and before any export: a value error is about the line as written,
    // and reporting it must not cost a file that was already there.
    values_present(args)?;
    if let Some(opt) = option_after_last_export(args) {
        return Err(format!(
            "{opt} has no --export or --all-pages after it; options apply to the exports that follow them, so put it before its --export"
        ));
    }
    // Nothing runs when one of the exports cannot be written.
    for a in args.windows(2) {
        if a[0] == "--export" {
            Export::of(&a[1])?;
        }
    }
    let mut s = Session::new();
    let mut page = 0usize;
    let mut scale = 1.0f64;
    let mut it = args.iter();
    let mut opened = false;
    let mut pdf_opts = json!({});
    let mut outline_text = false;
    // Earlier --cmd results, for `$N.path` references.
    let mut results: Vec<Value> = Vec::new();
    while let Some(a) = it.next() {
        let mut val = || value(a, it.next());
        match a.as_str() {
            "--in" => {
                let p = val()?;
                s.execute("file.open", &json!({"path": p})).map_err(|e| e.to_string())?;
                opened = true;
            }
            "--sample" => {
                s.execute("file.newSample", &json!({})).map_err(|e| e.to_string())?;
                opened = true;
            }
            "--cmd" => {
                if !opened {
                    s.execute("file.new", &json!({})).map_err(|e| e.to_string())?;
                    opened = true;
                }
                let c = val()?;
                let (id, p) = c.split_once('=').unwrap_or((&c, "{}"));
                let p: Value = serde_json::from_str(p).map_err(|e| format!("--cmd {id}: {e}"))?;
                let p = lantern_design_engine::script::resolve(&p, &results).map_err(|e| format!("--cmd {id}: {e}"))?;
                // A key the command's description doesn't name is an error, not a default (#776).
                lantern_design_engine::check_params(id, &p).map_err(|e| e.to_string())?;
                check_new_page_count(id, &p)?;
                let r = s.execute(id, &p).map_err(|e| e.to_string())?;
                if !r.is_null() {
                    print_json(serde_json::to_string(&r))?;
                }
                results.push(r);
            }
            "--page" => page = val()?.parse().map_err(|_| "bad --page")?,
            "--scale" => {
                // 0, a negative value and NaN made a 1×1 image; infinity, "no such page".
                scale = val()?.parse().ok().filter(|s: &f64| s.is_finite() && *s > 0.0).ok_or("bad --scale: expected a positive number")?;
            }
            "--pdf-options" => {
                // The export adds its path to them.
                pdf_opts = match serde_json::from_str(&val()?).map_err(|e| format!("--pdf-options: {e}"))? {
                    Value::Null => json!({}),
                    o @ Value::Object(_) => o,
                    _ => return Err("--pdf-options: expected a JSON object".to_string()),
                };
            }
            "--outline-text" => outline_text = true,
            "--export" => {
                let out = val()?;
                let mut options = pdf_opts.clone();
                if outline_text {
                    options["outlineText"] = json!(true);
                }
                handle_export(&mut s, &out, page, scale, &options)?;
            }
            "--all-pages" => {
                let dir = val()?;
                let n = s.doc().map_err(|e| e.to_string())?.doc.page_count();
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                for p in 0..n {
                    export(&mut s, &format!("{dir}/page-{:03}.png", p + 1), p, scale)?;
                }
            }
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(())
}

fn handle_export(s: &mut Session, out: &str, page: usize, scale: f64, pdf_opts: &Value) -> Result<(), String> {
    match Export::of(out)? {
        Export::Image => export(s, out, page, scale)?,
        Export::Pdf => {
            let mut p = pdf_opts.clone();
            p["path"] = json!(out);
            let r = s.execute("file.exportPdf", &p).map_err(|e| e.to_string())?;
            eprintln!("wrote {out} ({} pages, {} bytes)", r["pages"], r["bytes"]);
            print_export_warnings(&r);
        }
        Export::Document => {
            let r = s.execute("file.saveAs", &json!({"path": out})).map_err(|e| e.to_string())?;
            if let Some(path) = r["path"].as_str() {
                eprintln!("saved {path}");
            }
            print_export_warnings(&r);
        }
        Export::Pptx => {
            let r = s.execute("file.exportPptx", &json!({"path": out})).map_err(|e| e.to_string())?;
            eprintln!("wrote {out} ({} slides, {} bytes)", r["slides"], r["bytes"]);
            print_export_warnings(&r);
        }
        Export::Command(cmd) => {
            let params = json!({"path": out});
            let r = match s.execute(cmd, &params) {
                Err(EngineError::Disabled(..)) if cmd == "file.exportText" => {
                    let doc = &s.doc().map_err(|e| e.to_string())?.doc;
                    let id = doc.stories.values().max_by_key(|story| story.text.len()).map(|story| story.id.0)
                        .ok_or_else(|| format!("{out}: document has no stories to export"))?;
                    s.execute(cmd, &json!({"path": out, "story": id}))
                }
                result => result,
            }
            .map_err(|e| e.to_string())?;
            eprintln!("wrote {out} ({} bytes)", r["bytes"]);
            print_export_warnings(&r);
        }
    }
    Ok(())
}

fn print_export_warnings(result: &Value) {
    for warning in result["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        eprintln!("warning: {warning}");
    }
}

/// A page as PNG, or as JPEG for `.jpg` and `.jpeg`.
fn export(s: &mut Session, out: &str, page: usize, scale: f64) -> Result<(), String> {
    use lantern_design_render::{MAX_PAGE_PIXELS, MAX_SIDE};
    let st = s.doc().map_err(|e| e.to_string())?;
    if st.doc.page_loc(page).is_none() {
        return Err(format!("no such page {page}"));
    }
    let mut r = lantern_design_render::Renderer::new();
    let t = std::time::Instant::now();
    let img = r
        .render_page(&st.doc, &s.cache, page, scale, true, &lantern_design_render::RenderOptions { printing_only: true, ..Default::default() })
        .ok_or_else(|| format!("page {page}: image too large (max {MAX_SIDE} pixels per side and {MAX_PAGE_PIXELS} pixels total)"))?;
    let jpeg = lantern_file_formats::detect(out, &[]) == Some(lantern_file_formats::Format::Jpeg);
    let bytes = if jpeg { img.to_jpeg(90) } else { img.to_png() };
    lantern_design_engine::atomic::write_atomic(std::path::Path::new(out), &bytes).map_err(|e| format!("{out}: {e}"))?;
    eprintln!("wrote {out} ({}×{}, {:.1} ms, {} glyphs)", img.width, img.height, t.elapsed().as_secs_f64() * 1000.0, r.stats.glyphs);
    Ok(())
}

fn commands(filter: Option<&str>) -> Result<(), String> {
    let filter = filter.map(str::to_lowercase);
    let mut list = serde_json::to_value(Session::new().commands()).map_err(|e| format!("cannot serialize command list: {e}"))?;
    if let Some(commands) = list.as_array_mut() {
        commands.retain(|c| filter.as_ref().is_none_or(|f| c.to_string().to_lowercase().contains(f.as_str())));
    }
    print_json(serde_json::to_string_pretty(&list))
}

/// `describe ID`: one command's documentation.
fn describe(id: Option<&str>) -> Result<(), String> {
    let id = id.ok_or("usage: lantern-design-cli describe COMMAND")?;
    let s = Session::new();
    let all = serde_json::to_value(s.commands()).map_err(|e| e.to_string())?;
    let c = all.as_array().and_then(|a| a.iter().find(|c| c["id"] == id)).ok_or_else(|| {
        let near: Vec<String> = all
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["id"].as_str())
            .filter(|c| c.split('.').next() == id.split('.').next())
            .map(str::to_string)
            .collect();
        format!("no command `{id}`{}", if near.is_empty() { String::new() } else { format!(" (similar: {})", near.join(", ")) })
    })?;
    // Enablement depends on a live document and selection: not meaningful here.
    let mut c = c.clone();
    if let Some(o) = c.as_object_mut() {
        o.remove("enabled");
        o.remove("disabled_reason");
    }
    print_json(serde_json::to_string_pretty(&c))
}

/// `script`: run a command script headless (or in the running app with `--connect`).
fn script(args: &[String]) -> Result<(), String> {
    use lantern_design_mcp::{Backend, Headless, Remote, control_addr};
    let mut file: Option<String> = None;
    let mut setup: Vec<(String, Value)> = Vec::new();
    let mut connect: Option<String> = None;
    let mut allow_remote = false;
    let mut save: Option<String> = None;
    let mut export: Vec<(Export, String)> = Vec::new();
    let mut keep_going = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || value(a, it.next());
        match a.as_str() {
            "--in" => {
                let p = val()?;
                let cmd = if lantern_file_formats::detect(&p, &[]) == Some(lantern_file_formats::Format::Idml) { "file.openIdml" } else { "file.open" };
                setup.push((cmd.into(), json!({"path": p})));
            }
            "--sample" => setup.push(("file.newSample".into(), json!({}))),
            "--connect" => connect = Some(val()?),
            "--allow-remote" => allow_remote = true,
            "--save" => save = Some(val()?),
            "--export" => {
                let out = val()?;
                export.push((Export::of(&out)?, out));
            }
            "--keep-going" => keep_going = true,
            "--help" | "-h" => {
                outln!("{SCRIPT_HELP}");
                return Ok(());
            }
            f if !f.starts_with("--") && file.is_none() => file = Some(f.to_string()),
            other => return Err(format!("unknown script option `{other}`")),
        }
    }
    let source = file.as_deref().filter(|f| *f != "-");
    let bytes = match source {
        None => read_bounded(std::io::stdin().lock(), "stdin", MAX_SCRIPT_BYTES)?,
        Some(path) => read_bounded_file(path, MAX_SCRIPT_BYTES)?,
    };
    let text = String::from_utf8(bytes).map_err(|e| format!("{}: {e}", source.unwrap_or("stdin")))?;
    let steps = lantern_design_engine::script::parse(&text)?;
    let mut backend: Box<dyn Backend> = match &connect {
        Some(c) => {
            let addr = control_addr(c);
            Box::new(
                Remote::connect_with_remote(&addr, allow_remote)
                    .map_err(|e| format!("cannot connect to the Lantern Design app at {addr}: {e} (start it with `lantern-design --control PORT`)"))?,
            )
        }
        None => Box::new(Headless::with_document()),
    };
    let b = &mut *backend;
    let exec = |b: &mut dyn Backend, id: &str, p: Value| {
        check_new_page_count(id, &p)?;
        b.call("engine.execute", json!({"command": id, "params": p}))
    };
    for (c, p) in &setup {
        exec(b, c, p.clone())?;
    }
    let report = if keep_going {
        // Run every step; failures become {"error": …} results.
        let mut results: Vec<Value> = Vec::new();
        let mut failed = None;
        for (i, st) in steps.iter().enumerate() {
            let r = lantern_design_engine::script::resolve(&st.params, &results).and_then(|p| exec(b, &st.command, p));
            results.push(r.unwrap_or_else(|e| {
                failed.get_or_insert_with(|| (i, st.command.clone(), e.clone()));
                json!({"error": e, "command": st.command})
            }));
        }
        lantern_design_engine::script::Report { results, failed }
    } else {
        lantern_design_engine::script::run(&steps, |id, p| exec(b, id, p))
    };
    if report.failed.is_none() {
        if let Some(out) = &save {
            exec(b, "file.saveAs", json!({"path": out}))?;
        }
        for (kind, out) in &export {
            let p = json!({"path": out});
            let r = match kind {
                // PNG / JPEG of the first page.
                Export::Image => b.call("app.export", p)?,
                Export::Pdf => exec(b, "file.exportPdf", p)?,
                // A copy: the document in the app stays the file it is (`--save` is Save As).
                Export::Document => exec(b, "file.saveACopy", p)?,
                Export::Pptx => exec(b, "file.exportPptx", p)?,
                Export::Command(cmd) => exec(b, cmd, p)?,
            };
            // What the export itself reports (effects rasterised, transparency flattened…) goes
            // to stderr, as `run --export` prints it: the report on stdout covers only the steps.
            if matches!(kind, Export::Document) && let Some(path) = r["path"].as_str() {
                eprintln!("saved {path}");
            }
            print_export_warnings(&r);
        }
    }
    print_json(serde_json::to_string_pretty(&report.to_json()))?;
    match report.failed {
        Some((i, c, e)) => Err(format!("step {i} ({c}) failed: {e}")),
        None => Ok(()),
    }
}

/// `app`: one command or control-channel method in the running app.
fn app(args: &[String]) -> Result<(), String> {
    use lantern_design_mcp::{Backend, Remote, control_addr};
    let mut port = "7979".to_string();
    let mut allow_remote = false;
    let mut method: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" | "--connect" => port = value(a, it.next())?,
            "--allow-remote" => allow_remote = true,
            "--method" => method = Some(it.next().cloned().ok_or("--method needs a value")?),
            _ => rest.push(a.clone()),
        }
    }
    let addr = control_addr(&port);
    let mut r = Remote::connect_with_remote(&addr, allow_remote)
        .map_err(|e| format!("cannot connect to the Lantern Design app at {addr}: {e} (start it with `lantern-design --control {port}`)"))?;
    let json_arg =
        |s: Option<&String>| -> Result<Value, String> { s.map_or(Ok(json!({})), |t| serde_json::from_str(t).map_err(|e| format!("bad JSON: {e}"))) };
    let out = match method {
        Some(m) => r.call(&m, json_arg(rest.first())?)?,
        None => {
            let cmd = rest.first().ok_or("usage: lantern-design-cli app [--port PORT] COMMAND [JSON]")?;
            r.call("engine.execute", json!({"command": cmd, "params": json_arg(rest.get(1))?}))?
        }
    };
    print_json(serde_json::to_string_pretty(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_serialization_failure_reports_failure_status() {
        let invalid = std::collections::BTreeMap::from([((1, 2), "JSON object keys must be strings")]);
        let result = print_json(serde_json::to_string_pretty(&invalid));
        assert!(result.as_ref().is_err_and(|e| e.starts_with("cannot serialize JSON output:")));
        assert_eq!(report(result), ExitCode::FAILURE);
    }

    #[test]
    fn bounded_input_reads_at_most_one_byte_beyond_the_limit() {
        let mut input: &[u8] = b"abcdef";
        assert!(read_bounded(&mut input, "stdin", 3).is_err_and(|e| e.contains("stdin") && e.contains("3 bytes")));
        assert_eq!(input, b"ef");
        assert_eq!(read_bounded(input, "stdin", 2), Ok(b"ef".to_vec()));
    }
}
