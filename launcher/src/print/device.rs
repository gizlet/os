//! Asks a printer on the network about itself, without CUPS: whether it is
//! there, what it can print and what keeps it from printing.

use super::ipp::{self, Message, Value, GROUP_OPERATION, GROUP_PRINTER};
use super::transport;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrinterState {
    Idle,
    Printing,
    Stopped,
}

impl PrinterState {
    pub fn from_ipp(value: i32) -> PrinterState {
        match value {
            4 => PrinterState::Printing,
            5 => PrinterState::Stopped,
            _ => PrinterState::Idle,
        }
    }
}

/// What a printer said about itself. Saved when it is added, so jobs are
/// prepared for it without asking again.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    pub name: String,
    pub make_model: String,
    pub uuid: String,
    #[serde(skip)]
    pub state: Option<PrinterState>,
    #[serde(skip)]
    pub reasons: Vec<String>,
    #[serde(skip)]
    pub message: String,
    /// MIME types the printer reads, such as `application/pdf` and `image/urf`.
    pub formats: Vec<String>,
    /// PWG media names, such as `iso_a4_210x297mm`.
    pub media: Vec<String>,
    pub media_default: String,
    pub color: bool,
    pub duplex: bool,
    /// Whether the printer speaks AirPrint's raster, `image/urf`.
    pub airprint: bool,
    /// Whether the printer speaks IPP Everywhere's PWG raster.
    pub everywhere: bool,
    /// PWG raster resolutions, in dots per inch.
    pub pwg_resolutions: Vec<(u32, u32)>,
    /// PWG raster color types, such as `sgray_8` and `srgb_8`.
    pub pwg_types: Vec<String>,
    /// How the printer turns the back of a sheet for PWG raster: `normal`,
    /// `flipped`, `rotated` or `manual-tumble`.
    pub pwg_back: String,
    /// AirPrint raster capabilities, such as `W8`, `SRGB24`, `RS300-600` and `DM3`.
    pub urf: Vec<String>,
    pub copies: bool,
    /// The IPP version the printer answered, which every later request uses;
    /// (0, 0), as saved before it was recorded, means 2.0.
    pub ipp_version: (u8, u8),
}

impl Device {
    /// Whether Gizlet OS can print to it: it reads PDF, PWG raster or AirPrint raster.
    pub fn driverless(&self) -> bool {
        self.airprint || self.everywhere || self.formats.iter().any(|f| f == "application/pdf")
    }

    /// The IPP version to speak to the printer.
    pub fn version(&self) -> (u8, u8) {
        if self.ipp_version.0 == 0 { (2, 0) } else { self.ipp_version }
    }

    pub fn reads_pdf(&self) -> bool {
        self.formats.iter().any(|f| f == "application/pdf")
    }
}

const ATTRIBUTES: [&str; 17] = [
    "printer-info",
    "printer-name",
    "printer-make-and-model",
    "printer-uuid",
    "printer-state",
    "printer-state-reasons",
    "printer-state-message",
    "document-format-supported",
    "media-supported",
    "media-default",
    "print-color-mode-supported",
    "sides-supported",
    "urf-supported",
    "pwg-raster-document-resolution-supported",
    "pwg-raster-document-type-supported",
    "pwg-raster-document-sheet-back",
    "copies-supported",
];

/// Asks the printer at `uri` for its attributes.
pub fn query(uri: &str, timeout: Duration) -> Result<Device, String> {
    ask(uri, (2, 0), &ATTRIBUTES, timeout)
}

/// Asks only for the printer's state: whether it prints and what stops it.
pub fn state(uri: &str, version: (u8, u8), timeout: Duration) -> Result<Device, String> {
    ask(uri, version, &["printer-state", "printer-state-reasons", "printer-state-message"], timeout)
}

fn ask(uri: &str, version: (u8, u8), attributes: &[&str], timeout: Duration) -> Result<Device, String> {
    let mut request = Message::request(ipp::OP_GET_PRINTER_ATTRIBUTES, "printer-uri", uri);
    request.version = version;
    request.add_text(GROUP_OPERATION, ipp::TAG_NAME, "requesting-user-name", "gizlet");
    request.add_keywords(GROUP_OPERATION, "requested-attributes", attributes);
    let mut response = send(uri, &request, timeout)?;
    // server-error-version-not-supported: an IPP/1.1 printer.
    if response.code == 0x0503 {
        request.version = (1, 1);
        response = send(uri, &request, timeout)?;
    }
    if !response.ok() {
        return Err(response.status_text());
    }
    let mut device = from_response(&response);
    device.ipp_version = request.version;
    Ok(device)
}

fn send(uri: &str, request: &Message, timeout: Duration) -> Result<Message, String> {
    let body = transport::remote(uri, &request.encode(), timeout)?;
    Message::decode(&body).map(|(m, _)| m).map_err(|e| e.to_string())
}

fn from_response(response: &Message) -> Device {
    let printer = response.each(GROUP_PRINTER).next();
    let attribute = |name: &str| printer.and_then(|g| g.attributes.iter().find(|a| a.name == name));
    let all = |name: &str| -> Vec<String> { attribute(name).map(|a| a.texts().map(String::from).collect()).unwrap_or_default() };
    let one = |name: &str| all(name).into_iter().next().unwrap_or_default();
    let formats = all("document-format-supported");
    let state = attribute("printer-state").and_then(|a| a.int()).map(PrinterState::from_ipp);
    let make_model = one("printer-make-and-model");
    let mut name = one("printer-info");
    if name.is_empty() {
        name = if make_model.is_empty() { one("printer-name") } else { make_model.clone() };
    }
    let pwg_resolutions = attribute("pwg-raster-document-resolution-supported")
        .map(|a| {
            a.values
                .iter()
                .filter_map(|v| match v {
                    // Units 3 are dots per inch, 4 dots per centimeter.
                    Value::Resolution(x, y, 3) if *x > 0 && *y > 0 => Some((*x as u32, *y as u32)),
                    Value::Resolution(x, y, 4) if *x > 0 && *y > 0 => Some(((*x as f32 * 2.54).round() as u32, (*y as f32 * 2.54).round() as u32)),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let copies = attribute("copies-supported").is_some_and(|a| a.values.iter().any(|v| matches!(v, Value::Range(_, high) if *high > 1)));
    Device {
        name,
        make_model,
        uuid: one("printer-uuid").trim_start_matches("urn:uuid:").to_string(),
        state,
        reasons: all("printer-state-reasons").into_iter().filter(|r| r != "none").collect(),
        message: one("printer-state-message"),
        airprint: formats.iter().any(|f| f == "image/urf") || !all("urf-supported").is_empty(),
        everywhere: formats.iter().any(|f| f == "image/pwg-raster"),
        formats,
        media: all("media-supported"),
        media_default: one("media-default"),
        color: all("print-color-mode-supported").iter().any(|m| m == "color" || m == "auto"),
        duplex: all("sides-supported").iter().any(|s| s.starts_with("two-sided")),
        pwg_resolutions,
        pwg_types: all("pwg-raster-document-type-supported"),
        pwg_back: one("pwg-raster-document-sheet-back"),
        urf: all("urf-supported"),
        copies,
        ipp_version: response.version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print::ipp::{TAG_ENUM, TAG_KEYWORD, TAG_MIME, TAG_TEXT};

    #[test]
    fn an_airprint_printer_reads_from_its_attributes() {
        let mut response = Message { version: (2, 0), code: 0, request_id: 1, groups: Vec::new() };
        let mut add = |tag, name: &str, values: Vec<Value>| response.add(GROUP_PRINTER, tag, name, values);
        let texts = |v: &[&str]| v.iter().map(|s| Value::Text((*s).into())).collect::<Vec<_>>();
        add(TAG_TEXT, "printer-make-and-model", texts(&["HP Color LaserJet MFP M277dw"]));
        add(TAG_ENUM, "printer-state", vec![Value::Integer(5)]);
        add(TAG_KEYWORD, "printer-state-reasons", texts(&["media-jam-error"]));
        add(TAG_MIME, "document-format-supported", texts(&["application/pdf", "image/urf", "image/jpeg"]));
        add(TAG_KEYWORD, "print-color-mode-supported", texts(&["monochrome", "color"]));
        add(TAG_KEYWORD, "sides-supported", texts(&["one-sided", "two-sided-long-edge"]));
        add(TAG_KEYWORD, "urf-supported", texts(&["V1.4", "CP99", "W8", "SRGB24", "RS600", "DM1"]));
        add(0x32, "pwg-raster-document-resolution-supported", vec![Value::Resolution(300, 300, 3), Value::Resolution(236, 236, 4)]);
        add(0x33, "copies-supported", vec![Value::Range(1, 99)]);
        let device = from_response(&response);
        assert_eq!(device.name, "HP Color LaserJet MFP M277dw");
        assert_eq!(device.state, Some(PrinterState::Stopped));
        assert_eq!(device.reasons, ["media-jam-error"]);
        assert!(device.airprint && !device.everywhere && device.color && device.duplex && device.driverless() && device.reads_pdf() && device.copies);
        assert_eq!(device.urf, ["V1.4", "CP99", "W8", "SRGB24", "RS600", "DM1"]);
        assert_eq!(device.pwg_resolutions, [(300, 300), (599, 599)]);
        let saved: Device = serde_json::from_str(&serde_json::to_string(&device).unwrap()).unwrap();
        assert_eq!((saved.state, saved.urf.len()), (None, 6));
    }
}
