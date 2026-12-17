use cosmic_settings_printers_core::{EndpointSource, PrinterEntry, PrinterStatus};
use cups_rs::{Destination, PrinterState as CupsPrinterState};

use crate::ipp::{is_local_scheduler_uri, parse_uri_endpoint};

const PRINTER_FAX: u32 = 0x0004_0000;
const PRINTER_DISCOVERED: u32 = 0x0100_0000;

/// Converts a cups-rs destination into the type exposed by the printer API.
pub(in crate::cups) fn destination_to_printer_entry(mut destination: Destination) -> PrinterEntry {
    let queue_status = destination.state().to_string();
    let printer_uri = destination.uri().cloned();
    let device_uri = destination.device_uri().cloned();
    let id = destination.full_name();
    // those are read over IPP instead.
    if printer_uri.as_deref().is_some_and(is_local_scheduler_uri) {
        destination
            .options
            .retain(|name, _| !name.starts_with("marker-"));
    }
    let name = destination
        .info()
        .filter(|info| !info.is_empty())
        .cloned()
        .unwrap_or_else(|| id.clone());
    destination
        .options
        .insert("queue-status".to_string(), queue_status);
    let printer_state = match printer_status(&destination) {
        PrinterStatus::Offline => Some("5"),
        PrinterStatus::Ready | PrinterStatus::LowToner => Some("3"),
        PrinterStatus::Checking => None,
    };
    if let Some(printer_state) = printer_state {
        destination
            .options
            .insert("printer-state".to_string(), printer_state.to_string());
    }
    if !destination.options.contains_key("printer-location")
        && let Some(location) = destination.location()
    {
        destination
            .options
            .insert("printer-location".to_string(), location.clone());
    }
    if !destination.options.contains_key("printer-make-and-model")
        && let Some(model) = destination.make_and_model()
    {
        destination
            .options
            .insert("printer-make-and-model".to_string(), model.clone());
    }
    let mut printer = PrinterEntry::new(id, name, destination.is_default, destination.options);
    apply_endpoint(
        &mut printer,
        endpoint_from_uris(printer_uri.as_deref(), device_uri.as_deref()),
    );
    refresh_printer_function(&mut printer);
    printer
}

fn endpoint_from_uris(
    printer_uri: Option<&str>,
    device_uri: Option<&str>,
) -> Option<(String, u16)> {
    if printer_uri.is_some_and(is_local_scheduler_uri) {
        return device_uri.and_then(parse_uri_endpoint);
    }

    printer_uri
        .and_then(parse_uri_endpoint)
        .or_else(|| device_uri.and_then(parse_uri_endpoint))
}

/// Records whether the queue faxes rather than prints. Only the fax bit is read; the rest
/// of the CUPS printer type says nothing the UI uses.
pub(super) fn refresh_printer_function(printer: &mut PrinterEntry) {
    let faxes = printer
        .option("printer-type")
        .and_then(|printer_type| printer_type.parse::<u32>().ok())
        .is_some_and(|printer_type| printer_type & PRINTER_FAX != 0);

    printer.set_option("queue-function", if faxes { "fax" } else { "print" });
}

/// Returns whether libcups found the printer on the network rather than as a queue.
pub(super) fn is_discovered(printer: &PrinterEntry) -> bool {
    printer
        .option("printer-type")
        .and_then(|printer_type| printer_type.parse::<u32>().ok())
        .is_some_and(|printer_type| printer_type & PRINTER_DISCOVERED != 0)
}

/// Recomputes the endpoint after URI attributes are merged.
pub(super) fn refresh_printer_endpoint(printer: &mut PrinterEntry) {
    let device_uri = printer.device_uri().map(str::to_owned);
    apply_endpoint(
        printer,
        endpoint_from_uris(printer.printer_uri(), device_uri.as_deref()),
    );
}

/// Records the printer's web page at the address it was reached on.
pub(super) fn refresh_printer_web_page(printer: &mut PrinterEntry) {
    let Some(web_page) = printer.option("printer-more-info") else {
        return;
    };
    // cupsd over socket has no port.
    if let Some((host, port)) = printer
        .printer_uri()
        .filter(|uri| is_local_scheduler_uri(uri))
        .and_then(parse_uri_endpoint)
        && let Ok(mut page) = url::Url::parse(web_page)
        && page.port().is_none()
        && page.host_str() == Some(host.as_str())
        && page.set_port(Some(port)).is_ok()
    {
        printer.set_option("printer-more-info", page.as_str());
        return;
    }
    let Some(address) = printer.endpoint_address() else {
        return;
    };
    let Ok(mut page) = url::Url::parse(web_page) else {
        return;
    };

    let names_the_endpoint = page
        .host_str()
        .zip(printer.option("endpoint-hostname"))
        .is_some_and(|(host, endpoint)| host.eq_ignore_ascii_case(endpoint));
    if !names_the_endpoint || !is_mdns_name(page.host_str()) {
        return;
    }

    // Only the host: the port a page is served on is the printer's to choose, and the scheme's
    // default when it names none. The IPP port we connected on has nothing to do with it.
    if page.set_host(Some(&bracketed(address))).is_ok() {
        printer.set_option("web-page", page.as_str());
    }
}

/// Writes an address the way a URI must carry it, which for IPv6 means in brackets.
fn bracketed(address: &str) -> String {
    if address.contains(':') && !address.starts_with('[') {
        return format!("[{address}]");
    }

    address.to_string()
}

/// Returns whether a host is an mDNS name, which is one no ordinary resolver answers.
fn is_mdns_name(host: Option<&str>) -> bool {
    host.is_some_and(|host| {
        host.trim_end_matches('.')
            .to_ascii_lowercase()
            .ends_with(".local")
    })
}

pub(super) fn apply_endpoint(printer: &mut PrinterEntry, endpoint: Option<(String, u16)>) {
    if let Some((host, port)) = endpoint {
        printer.set_option("endpoint-hostname", host);
        printer.set_option("endpoint-port", port.to_string());
        printer.set_endpoint_source(EndpointSource::Uri);
    }
}

/// Maps CUPS state and toner reasons to the UI printer status.
fn printer_status(destination: &Destination) -> PrinterStatus {
    if destination
        .state_reasons()
        .iter()
        .any(|reason| reason.contains("toner-low") || reason.contains("toner-empty"))
    {
        return PrinterStatus::LowToner;
    }

    match destination.state() {
        CupsPrinterState::Idle | CupsPrinterState::Processing => PrinterStatus::Ready,
        CupsPrinterState::Stopped => PrinterStatus::Offline,
        CupsPrinterState::Unknown => PrinterStatus::Checking,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn destination(options: &[(&str, &str)]) -> Destination {
        Destination {
            name: "Test".to_string(),
            instance: None,
            is_default: false,
            options: options
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect::<HashMap<_, _>>(),
        }
    }

    #[test]
    fn leaves_unreported_destination_uris_absent() {
        let printer = destination_to_printer_entry(destination(&[]));

        assert_eq!(printer.printer_uri(), None);
        assert_eq!(printer.device_uri(), None);
    }

    #[test]
    fn preserves_reported_destination_uris() {
        let printer = destination_to_printer_entry(destination(&[
            ("printer-uri-supported", "ipps://printer.local/ipp/print"),
            ("device-uri", "ipp://printer.local/ipp/print"),
        ]));

        assert_eq!(
            printer.printer_uri(),
            Some("ipps://printer.local/ipp/print")
        );
        assert_eq!(printer.device_uri(), Some("ipp://printer.local/ipp/print"));
    }

    #[test]
    fn preserves_unknown_destination_options() {
        let printer =
            destination_to_printer_entry(destination(&[("vendor-example-option", "opaque-value")]));

        assert_eq!(
            printer.option("vendor-example-option"),
            Some("opaque-value")
        );
    }

    #[test]
    fn leaves_an_unreported_state_absent() {
        let printer = destination_to_printer_entry(destination(&[]));

        assert_eq!(printer.option("printer-state"), None);
    }

    #[test]
    fn preserves_a_stopped_state() {
        let printer = destination_to_printer_entry(destination(&[("printer-state", "5")]));

        assert_eq!(printer.option("printer-state"), Some("5"));
    }

    #[test]
    fn leaves_a_local_queues_supplies_to_be_read() {
        let printer = destination_to_printer_entry(destination(&[
            ("printer-uri-supported", "ipp://localhost/printers/Test"),
            ("marker-levels", "70"),
            ("marker-names", "Black\\ Toner"),
        ]));

        assert_eq!(printer.option("marker-levels"), None);
        assert_eq!(printer.option("marker-names"), None);
    }

    #[test]
    fn preserves_a_network_printers_supplies() {
        let printer = destination_to_printer_entry(destination(&[
            ("printer-uri-supported", "ipps://printer.local/ipp/print"),
            ("marker-levels", "70"),
        ]));

        assert_eq!(printer.option("marker-levels"), Some("70"));
    }

    #[test]
    fn stores_endpoint_from_remote_printer_uri() {
        let endpoint = endpoint_from_uris(
            Some("ipps://DESKTOP-96VEKVC-2.local:8880/ipp/print"),
            Some("ipps://Abd._ipps._tcp.local/"),
        );

        assert_eq!(
            endpoint,
            Some(("desktop-96vekvc-2.local".to_string(), 8880))
        );
    }

    #[test]
    fn skips_local_scheduler_uri_and_uses_device_uri() {
        let endpoint = endpoint_from_uris(
            Some("ipp://localhost/printers/Abd"),
            Some("ipp://localhost:60001/ipp/print"),
        );

        assert_eq!(endpoint, Some(("localhost".to_string(), 60001)));
    }

    #[test]
    fn leaves_endpoint_absent_when_no_network_uri_is_available() {
        let endpoint = endpoint_from_uris(
            Some("ipp://localhost/printers/Usb"),
            Some("usb://HP/DeskJet"),
        );

        assert_eq!(endpoint, None);
    }

    #[test]
    fn uses_device_uri_when_printer_uri_is_absent() {
        let endpoint = endpoint_from_uris(None, Some("ipp://printer.local:631/ipp/print"));

        assert_eq!(endpoint, Some(("printer.local".to_string(), 631)));
    }

    #[test]
    fn leaves_endpoint_absent_when_both_uris_are_absent() {
        assert_eq!(endpoint_from_uris(None, None), None);
    }

    fn with_web_page(options: &[(&str, &str)]) -> PrinterEntry {
        let mut printer = PrinterEntry::new(
            "Printer",
            "Printer",
            false,
            options
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect::<HashMap<_, _>>(),
        );
        refresh_printer_web_page(&mut printer);
        printer
    }

    #[test]
    fn an_mdns_page_is_offered_at_the_address_it_answered_on() {
        let printer = with_web_page(&[
            (
                "printer-more-info",
                "https://NPI24DE62.local:443/hp/device/info.html?tab=Networking",
            ),
            ("endpoint-hostname", "npi24de62.local"),
            ("endpoint-address", "192.168.0.181"),
        ]);

        assert_eq!(
            printer.web_page(),
            Some("https://192.168.0.181/hp/device/info.html?tab=Networking")
        );
    }

    #[test]
    fn a_page_keeps_a_port_the_scheme_does_not_imply() {
        let printer = with_web_page(&[
            (
                "printer-more-info",
                "http://NPIFA1A52.local:443/airprint_mob_status.htm",
            ),
            ("endpoint-hostname", "npifa1a52.local"),
            ("endpoint-address", "192.168.0.201"),
        ]);

        assert_eq!(
            printer.web_page(),
            Some("http://192.168.0.201:443/airprint_mob_status.htm")
        );
    }

    #[test]
    fn a_page_without_a_port_gains_none() {
        let printer = with_web_page(&[
            ("printer-more-info", "http://NPIDDF19F.local/status.htm"),
            ("endpoint-hostname", "npiddf19f.local"),
            ("endpoint-address", "192.168.0.72"),
            ("endpoint-port", "443"),
        ]);

        assert_eq!(printer.web_page(), Some("http://192.168.0.72/status.htm"));
    }

    #[test]
    fn a_resolvable_name_keeps_its_hostname() {
        let printer = with_web_page(&[
            ("printer-more-info", "https://printer.example.com/status"),
            ("endpoint-hostname", "printer.example.com"),
            ("endpoint-address", "192.0.2.10"),
        ]);

        assert_eq!(
            printer.web_page(),
            Some("https://printer.example.com/status")
        );
    }

    #[test]
    fn a_page_on_another_host_is_left_alone() {
        let printer = with_web_page(&[
            ("printer-more-info", "http://print-server.local/queue"),
            ("endpoint-hostname", "npiddf19f.local"),
            ("endpoint-address", "192.168.0.72"),
        ]);

        assert_eq!(printer.web_page(), Some("http://print-server.local/queue"));
    }

    #[test]
    fn cupsds_page_gains_the_port_its_queue_answers_on() {
        let printer = with_web_page(&[
            ("printer-uri-supported", "ipp://localhost/printers/PDF"),
            ("printer-more-info", "http://localhost/printers/PDF"),
        ]);

        assert_eq!(
            printer.web_page(),
            Some("http://localhost:631/printers/PDF")
        );
    }

    #[test]
    fn a_page_stands_as_it_is_without_an_address() {
        let printer = with_web_page(&[
            ("printer-more-info", "http://NPIDDF19F.local/status.htm"),
            ("endpoint-hostname", "npiddf19f.local"),
        ]);

        assert_eq!(
            printer.web_page(),
            Some("http://NPIDDF19F.local/status.htm")
        );
    }

    #[test]
    fn an_ipv6_address_is_bracketed() {
        let printer = with_web_page(&[
            ("printer-more-info", "http://printer.local:8000/status"),
            ("endpoint-hostname", "printer.local"),
            ("endpoint-address", "2001:db8::1"),
        ]);

        assert_eq!(printer.web_page(), Some("http://[2001:db8::1]:8000/status"));
    }

    fn with_printer_type(printer_type: Option<&str>) -> PrinterEntry {
        let mut printer = PrinterEntry::new(
            "Printer",
            "Printer",
            false,
            printer_type
                .map(|printer_type| ("printer-type".to_string(), printer_type.to_string()))
                .into_iter()
                .collect::<HashMap<_, _>>(),
        );
        refresh_printer_function(&mut printer);
        printer
    }

    #[test]
    fn the_fax_bit_marks_a_queue_as_a_fax() {
        // 262148 is FAX | BW, as a fax-capable queue reports it.
        assert!(with_printer_type(Some("262148")).is_fax());
    }

    #[test]
    fn a_queue_without_the_fax_bit_prints() {
        // 4 is BW alone, which is what the test fixtures report.
        assert!(!with_printer_type(Some("4")).is_fax());
        // 83886108 is MFP | DISCOVERED | DUPLEX | COLOR | BW: multi-function, but the
        // queue itself still prints.
        assert!(!with_printer_type(Some("83886108")).is_fax());
    }

    #[test]
    fn the_discovered_bit_marks_a_printer_without_a_queue() {
        // 16781332 is what CUPS 2.4 reports for a discovered printer, 4 for a queue.
        assert!(is_discovered(&with_printer_type(Some("16781332"))));
        // 12 is COLOR | BW: a colour queue, which is not discovered.
        assert!(!is_discovered(&with_printer_type(Some("12"))));
    }

    #[test]
    fn a_missing_or_unreadable_printer_type_prints() {
        assert!(!with_printer_type(None).is_fax());
        assert!(!with_printer_type(Some("")).is_fax());
        assert!(!with_printer_type(Some("not a number")).is_fax());
    }
}
