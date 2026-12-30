//! `gizlet print`: printers, jobs and the profile's defaults from the shell,
//! and the interface apps print through. Every listing takes `--json`.

use super::spool::{Job, JobOptions, Printer, Spool};
use super::{media, Request, Status};
use serde::Serialize;
use std::io::Read;
use std::time::Duration;

pub const USAGE: &str = "\
  print printers [--json]
                         list the printers added, with their state
  print discover [--json]
                         find IPP Everywhere and AirPrint printers nearby
  print add NAME|URI [--name NAME]
                         add a printer found nearby, or at an ipp:// or
                         ipps:// address
  print remove PRINTER   remove a printer and cancel its jobs
  print default [PRINTER]
                         show or set this profile's default printer
  print paper [MEDIA]    show or set this profile's default paper, such
                         as iso_a4_210x297mm or A4
  print submit FILE.pdf|- [--printer P] [--title T] [--copies N]
               [--media M] [--sides one-sided|two-sided-long-edge|
               two-sided-short-edge] [--color color|monochrome]
               [--quality draft|normal|high] [--wait] [--json]
                         print a PDF; prints the job's ID
  print status JOB [--json]
                         show a job's state and what stops it
  print jobs [--all] [--json]
                         list the jobs not finished, or the recent ones too
  print cancel JOB       cancel a job
  print test-page [PRINTER] [--wait]
                         print the test page";

#[derive(Serialize)]
struct PrinterReport<'a> {
    #[serde(flatten)]
    printer: &'a Printer,
    default: bool,
    status: Status,
    message: String,
}

#[derive(Serialize)]
struct JobReport<'a> {
    #[serde(flatten)]
    job: &'a Job,
    /// What keeps the job from printing, while it is not finished.
    status: Option<Status>,
}

fn json(value: &impl Serialize) -> Result<(), String> {
    println!("{}", serde_json::to_string_pretty(value).map_err(|e| e.to_string())?);
    Ok(())
}

fn job_line(job: &Job) -> String {
    let status = Status::of_job(job).filter(|s| !s.ok()).map(|s| format!(" ({})", s.word())).unwrap_or_default();
    let pages = if job.pages.1 > 0 && !job.state.finished() { format!(" {}/{}", job.pages.0, job.pages.1) } else { String::new() };
    format!("{}\t{}\t{}{}{}\t{}", job.id, job.printer, job.state.word(), pages, status, job.title)
}

fn job_id(text: &str) -> Result<u32, String> {
    text.trim().parse().map_err(|_| format!("{text} is not a job ID"))
}

pub fn main(args: &[String]) -> Result<(), String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let as_json = words.contains(&"--json");
    let wait = words.contains(&"--wait");
    let plain: Vec<&str> = words.iter().copied().filter(|w| !matches!(*w, "--json" | "--wait")).collect();
    let prefix = gizlet_base::paths::prefix();
    let prefix = prefix.as_path();
    let spool = Spool::new(prefix);
    match plain.as_slice() {
        ["worker"] => spool.serve(),
        [] | ["printers"] => {
            let preferences = super::preferences(prefix);
            let printers = spool.printers();
            let default = preferences.printer(&printers).map(|p| p.name.clone());
            // Ask every printer at once: each may take seconds to answer.
            let answers: Vec<_> = std::thread::scope(|scope| {
                let asks: Vec<_> = printers.iter().map(|p| scope.spawn(|| super::device::state(&p.uri, p.device.version(), super::QUERY_TIMEOUT))).collect();
                asks.into_iter().map(|a| a.join().unwrap_or_else(|_| Err("no answer".into()))).collect()
            });
            let reports: Vec<PrinterReport> = printers
                .iter()
                .zip(&answers)
                .map(|(printer, answer)| PrinterReport {
                    printer,
                    default: default.as_deref() == Some(printer.name.as_str()),
                    status: Status::of_answer(answer),
                    message: match answer {
                        Ok(d) => d.message.clone(),
                        Err(e) => e.clone(),
                    },
                })
                .collect();
            if as_json {
                return json(&reports);
            }
            if reports.is_empty() {
                println!("no printers; find one with `gizlet print discover`");
            }
            for r in reports {
                println!("{}\t{}\t{}{}", r.printer.name, r.status.word(), r.printer.uri, if r.default { "\tdefault" } else { "" });
            }
            Ok(())
        }
        ["discover"] => {
            let found = gizlet_base::mdns::browse(super::BROWSE_TIME)?;
            if as_json {
                return json(&found);
            }
            if found.is_empty() {
                println!("no printers answered on this network");
            }
            for printer in found {
                let kinds: Vec<&str> = [(printer.everywhere, "IPP Everywhere"), (printer.airprint, "AirPrint")].iter().filter(|(on, _)| *on).map(|(_, k)| *k).collect();
                println!("{}\t{}\t{}", printer.name, kinds.join(", "), printer.uris().first().cloned().unwrap_or_default());
            }
            Ok(())
        }
        ["add", target, rest @ ..] => {
            let name = match rest {
                [] => None,
                ["--name", name] => Some(*name),
                _ => return Err(format!("wrong arguments for print add\nusage:\n{USAGE}")),
            };
            let printer = if target.contains("://") {
                super::add_uri(prefix, target, name)?
            } else {
                let found = gizlet_base::mdns::browse(super::BROWSE_TIME)?;
                let found = found.iter().find(|f| f.name.eq_ignore_ascii_case(target)).ok_or_else(|| format!("no printer called {target} answered on this network"))?;
                super::add_found(prefix, found)?
            };
            println!("added {} at {}", printer.name, printer.uri);
            Ok(())
        }
        ["remove", name] => {
            let printer = super::remove(prefix, name)?;
            println!("removed {}", printer.name);
            Ok(())
        }
        ["default"] => {
            match super::preferences(prefix).printer(&spool.printers()) {
                Some(printer) => println!("{}", printer.name),
                None => println!("no default printer"),
            }
            Ok(())
        }
        ["default", name] => {
            let printer = spool.printer(name).ok_or_else(|| format!("no printer is called {name}"))?;
            let mut preferences = super::preferences(prefix);
            preferences.printer = Some(printer.name.clone());
            super::save_preferences(prefix, &preferences)?;
            println!("{} is this profile's default printer", printer.name);
            Ok(())
        }
        ["paper"] => {
            let preferences = super::preferences(prefix);
            for m in media::MEDIA {
                let mark = if m.pwg == preferences.media() { "\tdefault" } else { "" };
                println!("{}\t{}{mark}", m.pwg, m.label_en);
            }
            Ok(())
        }
        ["paper", name] => {
            let paper = media::find(name).ok_or_else(|| format!("{name} is not a paper size Gizlet OS offers; see `gizlet print paper`"))?;
            let mut preferences = super::preferences(prefix);
            preferences.media = Some(paper.pwg.into());
            super::save_preferences(prefix, &preferences)?;
            println!("{} is this profile's default paper", paper.label_en);
            Ok(())
        }
        ["submit", file, rest @ ..] => {
            let request = parse_request(rest)?;
            let mut pdf = Vec::new();
            if *file == "-" {
                std::io::stdin().take(super::spool::MAX_DOCUMENT as u64 + 1).read_to_end(&mut pdf).map_err(|e| e.to_string())?;
            } else {
                let opened = std::fs::File::open(file).map_err(|e| format!("{file}: {e}"))?;
                opened.take(super::spool::MAX_DOCUMENT as u64 + 1).read_to_end(&mut pdf).map_err(|e| format!("{file}: {e}"))?;
            }
            let job = super::submit(prefix, &pdf, &request)?;
            finish_job(prefix, job, wait, as_json)
        }
        ["test-page"] => {
            let printer = super::preferences(prefix).printer(&spool.printers()).map(|p| p.name.clone()).ok_or("no default printer; name one")?;
            finish_job(prefix, super::test_page(prefix, &printer)?, wait, as_json)
        }
        ["test-page", name] => finish_job(prefix, super::test_page(prefix, name)?, wait, as_json),
        ["status", id] => {
            let job = spool.job(job_id(id)?)?;
            if as_json {
                return json(&JobReport { status: Status::of_job(&job), job: &job });
            }
            println!("{}", job_line(&job));
            if !job.message.is_empty() {
                println!("{}", job.message);
            }
            Ok(())
        }
        ["jobs", rest @ ..] if rest.is_empty() || rest == ["--all"] => {
            let jobs = spool.jobs(!rest.is_empty());
            if as_json {
                return json(&jobs.iter().map(|job| JobReport { status: Status::of_job(job), job }).collect::<Vec<_>>());
            }
            for job in &jobs {
                println!("{}", job_line(job));
            }
            Ok(())
        }
        ["cancel", id] => {
            let id = job_id(id)?;
            let mut job = spool.cancel(id)?;
            if !job.state.finished() {
                // The worker stops it within a moment.
                job = super::wait(prefix, id, Duration::from_secs(15))?;
                if !job.state.finished() {
                    return Err(format!("the printer has not confirmed canceling print job {id} yet; it is asked again until it does"));
                }
            }
            match job.state {
                super::spool::JobState::Canceled => {
                    println!("canceled print job {id}");
                    Ok(())
                }
                // The printer had finished it before it could be stopped.
                state => Err(format!("print job {id} ended as {} before it could be canceled", state.word())),
            }
        }
        _ => Err(format!("wrong arguments for print\nusage:\n{USAGE}")),
    }
}

/// Prints the job's ID, or with `wait` follows it to its end and fails unless it printed.
fn finish_job(prefix: &std::path::Path, job: Job, wait: bool, as_json: bool) -> Result<(), String> {
    let job = if wait { super::wait(prefix, job.id, Duration::from_secs(3600))? } else { job };
    if as_json {
        json(&JobReport { status: Status::of_job(&job), job: &job })?;
    } else if wait {
        println!("{}", job_line(&job));
    } else {
        println!("{}", job.id);
    }
    if wait && job.state != super::spool::JobState::Completed {
        let message = if job.message.is_empty() { job.state.word().to_string() } else { job.message.clone() };
        return Err(format!("print job {} did not print: {message}", job.id));
    }
    Ok(())
}

fn parse_request(args: &[&str]) -> Result<Request, String> {
    let mut request = Request { printer: None, options: JobOptions { copies: 1, ..JobOptions::default() } };
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?.to_string();
        let options = &mut request.options;
        match *flag {
            "--printer" => request.printer = Some(value),
            "--title" => options.title = value,
            "--copies" => options.copies = value.parse().ok().filter(|n| (1..=99).contains(n)).ok_or("--copies takes 1 to 99")?,
            "--media" => options.media = Some(media::find(&value).map(|m| m.pwg.to_string()).or_else(|| media::pwg_size(&value).map(|_| value.clone())).ok_or_else(|| format!("unknown paper {value}"))?),
            "--sides" if matches!(value.as_str(), "one-sided" | "two-sided-long-edge" | "two-sided-short-edge") => options.sides = Some(value),
            "--color" if matches!(value.as_str(), "color" | "monochrome") => options.color = Some(value),
            "--quality" if matches!(value.as_str(), "draft" | "normal" | "high") => options.quality = Some(value),
            _ => return Err(format!("unknown option {flag} {value}")),
        }
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_options_are_checked() {
        let request = parse_request(&["--printer", "Office", "--copies", "2", "--media", "A4", "--sides", "two-sided-long-edge", "--color", "monochrome"]).unwrap();
        assert_eq!(request.printer.as_deref(), Some("Office"));
        assert_eq!((request.options.copies, request.options.media.as_deref()), (2, Some("iso_a4_210x297mm")));
        assert_eq!(parse_request(&["--media", "iso_a3_297x420mm"]).unwrap().options.media.as_deref(), Some("iso_a3_297x420mm"));
        assert!(parse_request(&["--copies", "0"]).is_err());
        assert!(parse_request(&["--sides", "both"]).is_err());
        assert!(parse_request(&["--media"]).is_err());
    }
}
