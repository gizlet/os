//! Printing on Gizlet OS: printers on the local network that speak IPP
//! Everywhere or AirPrint, found with multicast DNS or added by address.
//!
//! Everything lives in the Launcher's CLI, so a system update brings it: the
//! queue and its worker ([`spool`]), IPP ([`ipp`]) over curl, and the raster
//! formats such printers read, drawn with PDFium from Gizlet runtime 1. Apps
//! print through `gizlet print`, and Settings → Printers sets the current
//! profile's default printer and paper.

pub mod cli;
pub mod device;
pub mod ipp;
pub mod mdns;
pub mod media;
pub mod pdf;
pub mod pdfium;
pub mod raster;
pub mod render;
pub mod spool;
pub mod testpage;
pub mod transport;

use device::PrinterState;
use serde::Serialize;
use spool::{Job, JobOptions, Printer, Spool};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a printer has to answer when it is added or asked for its state.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(8);
/// How long discovery listens for printers.
pub const BROWSE_TIME: Duration = Duration::from_secs(3);

/// The current profile's printing choices, in `<profile>/print.ini`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preferences {
    /// The default printer's name.
    pub printer: Option<String>,
    /// The default paper, a PWG media name.
    pub media: Option<String>,
}

impl Preferences {
    pub fn path(profile: &Path) -> PathBuf {
        profile.join("print.ini")
    }

    pub fn parse(text: &str) -> Preferences {
        let mut preferences = Preferences::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match key.trim() {
                "printer" => preferences.printer = Some(value.to_string()),
                "media" => preferences.media = Some(value.to_string()),
                _ => {}
            }
        }
        preferences
    }

    pub fn render(&self) -> String {
        format!(
            "# The default printer and paper of this profile (Settings → Printers).\nprinter = {}\nmedia = {}\n",
            self.printer.as_deref().unwrap_or_default(),
            self.media.as_deref().unwrap_or_default()
        )
    }

    pub fn load(path: &Path) -> Preferences {
        std::fs::read_to_string(path).map(|text| Preferences::parse(&text)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("ini.new");
        std::fs::write(&tmp, self.render())?;
        std::fs::rename(&tmp, path)
    }

    /// The paper to use: the profile's, else A4.
    pub fn media(&self) -> &str {
        self.media.as_deref().unwrap_or(media::DEFAULT)
    }

    /// The printer to use among `printers`: the profile's default while it
    /// exists, else the one added first. A child profile, which cannot open
    /// Settings, can always print to one.
    pub fn printer<'a>(&self, printers: &'a [Printer]) -> Option<&'a Printer> {
        if let Some(name) = &self.printer {
            if let Some(found) = printers.iter().find(|p| p.name.eq_ignore_ascii_case(name)) {
                return Some(found);
            }
        }
        printers.iter().min_by_key(|p| (p.added, p.name.to_lowercase()))
    }
}

/// The current profile's preferences file.
pub fn preferences_path(prefix: &Path) -> Result<PathBuf, String> {
    crate::profiles::Profiles::new(prefix.to_path_buf()).current_dir().map(|dir| Preferences::path(&dir))
}

pub fn preferences(prefix: &Path) -> Preferences {
    preferences_path(prefix).map(|path| Preferences::load(&path)).unwrap_or_default()
}

pub fn save_preferences(prefix: &Path, preferences: &Preferences) -> Result<(), String> {
    let path = preferences_path(prefix)?;
    preferences.save(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// What keeps a printer or a job from going on, as people know it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Ready,
    Printing,
    /// The printer does not answer.
    Offline,
    OutOfPaper,
    Jam,
    DoorOpen,
    OutOfInk,
    /// Stopped at the printer, or another error it reports, with its message.
    Stopped(String),
}

impl Status {
    /// The status from a printer's state, its IPP state reasons and message.
    /// A reason counts when it is an error or carries no severity suffix.
    pub fn of(state: PrinterState, reasons: &[String], message: &str) -> Status {
        let reason = |names: &[&str]| {
            reasons.iter().any(|r| {
                let error = !r.ends_with("-warning") && !r.ends_with("-report");
                let base = r.strip_suffix("-error").unwrap_or(r);
                error && names.contains(&base)
            })
        };
        if reasons.iter().any(|r| r == "offline-report" || r.starts_with("offline") || r.starts_with("connecting-to-device")) {
            return Status::Offline;
        }
        if reason(&["media-jam", "input-tray-feed"]) {
            return Status::Jam;
        }
        if reason(&["media-empty", "media-needed", "input-tray-missing"]) {
            return Status::OutOfPaper;
        }
        if reason(&["door-open", "cover-open", "interlock-open"]) {
            return Status::DoorOpen;
        }
        if reason(&["toner-empty", "marker-supply-empty", "ink-empty"]) {
            return Status::OutOfInk;
        }
        if let Some(other) = reasons.iter().find(|r| r.ends_with("-error") || r.as_str() == "paused") {
            return Status::Stopped(if message.is_empty() { other.clone() } else { message.to_string() });
        }
        match state {
            PrinterState::Printing => Status::Printing,
            PrinterState::Stopped => Status::Stopped(message.to_string()),
            PrinterState::Idle => Status::Ready,
        }
    }

    /// A printer's status from its answer, or offline without one.
    pub fn of_answer(answer: &Result<device::Device, String>) -> Status {
        match answer {
            Ok(d) => Status::of(d.state.unwrap_or(PrinterState::Idle), &d.reasons, &d.message),
            Err(_) => Status::Offline,
        }
    }

    /// What keeps a job from printing, from the reasons the worker recorded.
    pub fn of_job(job: &Job) -> Option<Status> {
        if job.state.finished() {
            return None;
        }
        let printing = job.state == spool::JobState::Processing;
        let status = Status::of(if printing { PrinterState::Printing } else { PrinterState::Idle }, &job.reasons, &job.message);
        Some(status)
    }

    pub fn word(&self) -> &'static str {
        match self {
            Status::Ready => "ready",
            Status::Printing => "printing",
            Status::Offline => "offline",
            Status::OutOfPaper => "out-of-paper",
            Status::Jam => "jam",
            Status::DoorOpen => "door-open",
            Status::OutOfInk => "out-of-ink",
            Status::Stopped(_) => "stopped",
        }
    }

    pub fn ok(&self) -> bool {
        matches!(self, Status::Ready | Status::Printing)
    }
}

/// Adds the printer at `uri`, after asking it what it can do.
pub fn add_uri(prefix: &Path, uri: &str, name: Option<&str>) -> Result<Printer, String> {
    let uri = uri.trim();
    transport::http_url(uri)?;
    let device = device::query(uri, QUERY_TIMEOUT).map_err(|e| format!("{uri} did not answer: {e}"))?;
    if !device.driverless() {
        return Err(format!("{} reads neither PDF, IPP Everywhere nor AirPrint raster", device.name));
    }
    let info = name.map(str::to_string).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| device.name.clone());
    added(prefix, Spool::new(prefix).add_printer(&info, uri, device)?)
}

/// Adds a printer found on the network: its first address that answers.
pub fn add_found(prefix: &Path, found: &mdns::Found) -> Result<Printer, String> {
    let spool = Spool::new(prefix);
    if let Some(existing) = spool.printers().into_iter().find(|p| found.matches(&p.uri) || (!found.uuid.is_empty() && p.device.uuid == found.uuid)) {
        return Ok(existing);
    }
    let mut last = format!("{} has no IPP address", found.name);
    for uri in found.uris() {
        match device::query(&uri, QUERY_TIMEOUT) {
            Ok(device) if device.driverless() => return added(prefix, spool.add_printer(&found.name, &uri, device)?),
            Ok(device) => last = format!("{} reads neither PDF, IPP Everywhere nor AirPrint raster", device.name),
            Err(e) => last = format!("{} did not answer: {e}", found.name),
        }
    }
    Err(last)
}

/// The first printer becomes the default of a profile without one.
fn added(prefix: &Path, printer: Printer) -> Result<Printer, String> {
    let mut preferences = preferences(prefix);
    if preferences.printer.is_none() {
        preferences.printer = Some(printer.name.clone());
        let _ = save_preferences(prefix, &preferences);
    }
    Ok(printer)
}

/// Removes a printer, its jobs and the current profile's choice of it.
pub fn remove(prefix: &Path, name: &str) -> Result<Printer, String> {
    let removed = Spool::new(prefix).remove_printer(name)?;
    let mut preferences = preferences(prefix);
    if preferences.printer.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&removed.name)) {
        preferences.printer = None;
        save_preferences(prefix, &preferences)?;
    }
    Ok(removed)
}

/// What an app asks for; unset options take the profile's defaults.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub printer: Option<String>,
    pub options: JobOptions,
}

/// Queues a PDF for the chosen printer, or the profile's default.
pub fn submit(prefix: &Path, pdf: &[u8], request: &Request) -> Result<Job, String> {
    let spool = Spool::new(prefix);
    let printers = spool.printers();
    let preferences = preferences(prefix);
    let printer = match &request.printer {
        Some(name) => printers.iter().find(|p| p.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("no printer is called {name}"))?,
        None => preferences.printer(&printers).ok_or("no printer is set up; add one in Settings → Printers")?,
    };
    let mut options = request.options.clone();
    if options.media.is_none() {
        options.media = Some(preferences.media().to_string());
    }
    spool.submit(&printer.name, pdf, &options)
}

/// Prints the test page on `printer` in the profile's paper.
pub fn test_page(prefix: &Path, printer: &str) -> Result<Job, String> {
    let spool = Spool::new(prefix);
    let found = spool.printer(printer).ok_or_else(|| format!("no printer is called {printer}"))?;
    let paper = media::find(preferences(prefix).media()).copied().unwrap_or(media::MEDIA[0]);
    let pdf = testpage::build(&testpage::Details { printer: found.device.name.clone(), uri: found.uri.clone(), media: paper });
    let options = JobOptions { title: "Gizlet OS test page".into(), copies: 1, media: Some(paper.pwg.into()), ..JobOptions::default() };
    spool.submit(&found.name, &pdf, &options)
}

/// Waits up to `timeout` for a job to finish and returns it as it is then.
pub fn wait(prefix: &Path, id: u32, timeout: Duration) -> Result<Job, String> {
    let spool = Spool::new(prefix);
    let start = std::time::Instant::now();
    loop {
        let job = spool.job(id)?;
        if job.state.finished() || start.elapsed() >= timeout {
            return Ok(job);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printer(name: &str) -> Printer {
        Printer { name: name.into(), uri: format!("ipp://{name}.local/ipp/print"), device: device::Device::default(), added: 0 }
    }

    #[test]
    fn preferences_choose_the_default_printer_and_paper() {
        let preferences = Preferences::parse("# comment\nprinter = Office\nmedia = na_letter_8.5x11in\n");
        assert_eq!(Preferences::parse(&preferences.render()), preferences);
        let mut printers = vec![printer("Lab"), printer("Office")];
        assert_eq!(preferences.printer(&printers).unwrap().name, "Office");
        assert_eq!(preferences.media(), "na_letter_8.5x11in");
        // Without a default, or with one removed since, the printer added first.
        printers[0].added = 20;
        printers[1].added = 10;
        let none = Preferences::parse("printer =\n");
        assert_eq!(none.printer(&printers).unwrap().name, "Office");
        assert_eq!(Preferences::parse("printer = Gone\n").printer(&printers).unwrap().name, "Office");
        assert!(none.printer(&[]).is_none());
        assert_eq!(none.media(), "iso_a4_210x297mm");
    }

    #[test]
    fn reasons_say_what_keeps_a_printer_from_printing() {
        let of = |state, reasons: &[&str]| Status::of(state, &reasons.iter().map(|r| r.to_string()).collect::<Vec<_>>(), "");
        assert_eq!(of(PrinterState::Idle, &[]), Status::Ready);
        assert_eq!(of(PrinterState::Printing, &["toner-low-warning"]), Status::Printing);
        assert_eq!(of(PrinterState::Printing, &["connecting-to-device"]), Status::Offline);
        assert_eq!(of(PrinterState::Idle, &["offline-report"]), Status::Offline);
        assert_eq!(of(PrinterState::Stopped, &["media-empty-error"]), Status::OutOfPaper);
        assert_eq!(of(PrinterState::Stopped, &["media-needed"]), Status::OutOfPaper);
        assert_eq!(of(PrinterState::Stopped, &["media-jam-error"]), Status::Jam);
        assert_eq!(of(PrinterState::Stopped, &["door-open-error"]), Status::DoorOpen);
        assert_eq!(of(PrinterState::Stopped, &["toner-empty-error"]), Status::OutOfInk);
        assert_eq!(of(PrinterState::Idle, &["media-empty-report"]), Status::Ready);
        assert_eq!(of(PrinterState::Idle, &["media-empty-warning"]), Status::Ready);
        assert_eq!(of(PrinterState::Stopped, &["paused"]), Status::Stopped("paused".into()));
        assert_eq!(Status::of_answer(&Err("timeout".into())), Status::Offline);
    }
}
