use futures_util::{Stream, StreamExt};
use std::path::PathBuf;
use zlink::Connection;

pub use cosmic_settings_printers_core::{
    AddPrinterDiscoveryReply, AddPrinterDiscoveryState, ConfigureDiscoveredPrinterRequest,
    ConfigurePrinterAtAddressRequest, ConfigurePrinterReply, DiscoveredPhysicalPrinter,
    DiscoveryGeneration, Error, GetJobsReply, GetPrinterSuppliesReply, GroupedDestination,
    IdentityConfidenceKind, JobFilter, JobInfo, JobState, ListManualSetupApplicationsReply,
    ListPrinterApplicationsReply, ListPrintersReply, ManualSetupPrinterApplication,
    PaCandidateState, PrintTestPageReply, PrinterApplication, PrinterApplicationCandidateSummary,
    PrinterApplicationCapabilities, PrinterApplicationScanState, PrinterApplicationScanStatus,
    PrinterApplicationState, PrinterAtAddress, PrinterConfigurationState, PrinterEntry,
    PrinterStatus, PrintersAtAddressReply, PrintersEvent, PrintersEventKind,
    StartAddPrinterDiscoveryReply, SupplyLevel, group_printers, printers_match,
};

mod protocol;

pub type ClientResult<T> = Result<T, ClientError>;

#[derive(Debug)]
#[non_exhaustive]
pub enum ClientError {
    RuntimeDirectoryUnavailable,
    Transport(zlink::Error),
    Service(cosmic_settings_printers_core::Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RuntimeDirectoryUnavailable => {
                formatter.write_str("the runtime directory is unavailable")
            }
            Self::Transport(error) => write!(formatter, "printer service transport error: {error}"),
            Self::Service(error) => write!(formatter, "printer service error: {error}"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RuntimeDirectoryUnavailable => None,
            Self::Transport(error) => Some(error),
            Self::Service(error) => Some(error),
        }
    }
}

impl From<zlink::Error> for ClientError {
    fn from(error: zlink::Error) -> Self {
        Self::Transport(error)
    }
}

impl From<cosmic_settings_printers_core::Error> for ClientError {
    fn from(error: cosmic_settings_printers_core::Error) -> Self {
        Self::Service(error)
    }
}

pub async fn connect() -> ClientResult<Client> {
    Client::connect().await
}

pub struct Client {
    conn: Connection<zlink::tokio::unix::Stream>,
}

impl Client {
    pub async fn connect() -> ClientResult<Self> {
        let path = socket_path()?;
        let conn = zlink::tokio::unix::connect(path)
            .await
            .map_err(ClientError::Transport)?;

        Ok(Self { conn })
    }

    pub async fn printers(&mut self) -> ClientResult<Vec<PrinterEntry>> {
        let reply = flatten(protocol::CosmicPrintersProxy::list_printers(&mut self.conn).await)?;
        Ok(reply.printers)
    }

    pub async fn printer(&mut self, printer_id: &str) -> ClientResult<PrinterEntry> {
        flatten(
            protocol::CosmicPrintersProxy::get_printer(&mut self.conn, printer_id.to_owned()).await,
        )
    }

    /// Starts a background libcups refresh of the available destination cache.
    pub async fn refresh_available_destinations(&mut self) -> ClientResult<()> {
        flatten(protocol::CosmicPrintersProxy::refresh_available_destinations(&mut self.conn).await)
    }

    /// Starts long-running discovery of local Printer Applications.
    pub async fn start_printer_application_discovery(&mut self) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::start_printer_application_discovery(&mut self.conn)
                .await,
        )
    }

    pub async fn start_add_printer_discovery(
        &mut self,
    ) -> ClientResult<StartAddPrinterDiscoveryReply> {
        flatten(protocol::CosmicPrintersProxy::start_add_printer_discovery(&mut self.conn).await)
    }

    pub async fn add_printer_discovery(&mut self) -> ClientResult<AddPrinterDiscoveryReply> {
        flatten(protocol::CosmicPrintersProxy::get_add_printer_discovery(&mut self.conn).await)
    }

    pub async fn configure_discovered_printer(
        &mut self,
        request: ConfigureDiscoveredPrinterRequest,
    ) -> ClientResult<ConfigurePrinterReply> {
        flatten(
            protocol::CosmicPrintersProxy::configure_discovered_printer(&mut self.conn, request)
                .await,
        )
    }

    pub async fn printer_configuration(
        &mut self,
        operation_id: &str,
    ) -> ClientResult<ConfigurePrinterReply> {
        flatten(
            protocol::CosmicPrintersProxy::get_printer_configuration(
                &mut self.conn,
                operation_id.to_owned(),
            )
            .await,
        )
    }

    pub async fn manual_setup_printer_applications(
        &mut self,
    ) -> ClientResult<Vec<ManualSetupPrinterApplication>> {
        let reply = flatten(
            protocol::CosmicPrintersProxy::list_manual_setup_printer_applications(&mut self.conn)
                .await,
        )?;
        Ok(reply.printer_applications)
    }

    pub async fn printers_at_address(
        &mut self,
        host: String,
        port: Option<u16>,
    ) -> ClientResult<PrintersAtAddressReply> {
        flatten(
            protocol::CosmicPrintersProxy::find_printers_at_address(&mut self.conn, host, port)
                .await,
        )
    }

    pub async fn configure_printer_at_address(
        &mut self,
        request: ConfigurePrinterAtAddressRequest,
    ) -> ClientResult<ConfigurePrinterReply> {
        flatten(
            protocol::CosmicPrintersProxy::configure_printer_at_address(&mut self.conn, request)
                .await,
        )
    }

    pub async fn printer_applications(&mut self) -> ClientResult<Vec<PrinterApplication>> {
        let reply = flatten(
            protocol::CosmicPrintersProxy::list_printer_applications(&mut self.conn).await,
        )?;
        Ok(reply.printer_applications)
    }

    pub async fn printer_events(
        &mut self,
    ) -> ClientResult<impl Stream<Item = ClientResult<PrintersEvent>> + '_> {
        let events = protocol::CosmicPrintersProxy::watch_printers(&mut self.conn).await?;
        Ok(events.map(flatten))
    }

    pub async fn delete_printer(&mut self, printer_id: &str) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::delete_printer(&mut self.conn, printer_id.to_owned())
                .await,
        )
    }

    pub async fn set_printer_accept_jobs(
        &mut self,
        printer_id: &str,
        enabled: bool,
        reason: &str,
    ) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::set_printer_accept_jobs(
                &mut self.conn,
                printer_id.to_owned(),
                enabled,
                reason.to_owned(),
            )
            .await,
        )
    }

    pub async fn set_printer_default(&mut self, printer_id: &str) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::set_printer_default(
                &mut self.conn,
                printer_id.to_owned(),
            )
            .await,
        )
    }

    pub async fn clear_printer_default(&mut self) -> ClientResult<()> {
        flatten(protocol::CosmicPrintersProxy::clear_printer_default(&mut self.conn).await)
    }

    pub async fn set_printer_option_default(
        &mut self,
        printer_id: &str,
        option: &str,
        values: &[String],
    ) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::set_printer_option_default(
                &mut self.conn,
                printer_id.to_owned(),
                option.to_owned(),
                values.to_vec(),
            )
            .await,
        )
    }

    pub async fn set_printer_enabled(
        &mut self,
        printer_id: &str,
        enabled: bool,
    ) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::set_printer_enabled(
                &mut self.conn,
                printer_id.to_owned(),
                enabled,
            )
            .await,
        )
    }

    pub async fn set_printer_info(&mut self, printer_id: &str, info: &str) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::set_printer_info(
                &mut self.conn,
                printer_id.to_owned(),
                info.to_owned(),
            )
            .await,
        )
    }

    pub async fn set_printer_location(
        &mut self,
        printer_id: &str,
        location: &str,
    ) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::set_printer_location(
                &mut self.conn,
                printer_id.to_owned(),
                location.to_owned(),
            )
            .await,
        )
    }

    pub async fn print_test_page(&mut self, printer_id: &str) -> ClientResult<i32> {
        let reply = flatten(
            protocol::CosmicPrintersProxy::print_test_page(&mut self.conn, printer_id.to_owned())
                .await,
        )?;
        Ok(reply.job_id)
    }

    pub async fn printer_supplies(&mut self, printer_id: &str) -> ClientResult<Vec<SupplyLevel>> {
        let reply = flatten(
            protocol::CosmicPrintersProxy::get_printer_supplies(
                &mut self.conn,
                printer_id.to_owned(),
            )
            .await,
        )?;
        Ok(reply.supplies)
    }

    pub async fn jobs(
        &mut self,
        printer_id: &str,
        filter: JobFilter,
    ) -> ClientResult<Vec<JobInfo>> {
        let reply = flatten(
            protocol::CosmicPrintersProxy::get_jobs(
                &mut self.conn,
                printer_id.to_owned(),
                job_filter(filter).to_owned(),
            )
            .await,
        )?;
        Ok(reply.jobs)
    }

    pub async fn move_job(
        &mut self,
        source_printer_id: &str,
        job_id: i32,
        destination_printer_id: &str,
    ) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::move_job(
                &mut self.conn,
                source_printer_id.to_owned(),
                job_id,
                destination_printer_id.to_owned(),
            )
            .await,
        )
    }

    pub async fn pause_job(&mut self, printer_id: &str, job_id: i32) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::pause_job(&mut self.conn, printer_id.to_owned(), job_id)
                .await,
        )
    }

    pub async fn resume_job(&mut self, printer_id: &str, job_id: i32) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::resume_job(
                &mut self.conn,
                printer_id.to_owned(),
                job_id,
            )
            .await,
        )
    }

    pub async fn cancel_job(&mut self, printer_id: &str, job_id: i32) -> ClientResult<()> {
        flatten(
            protocol::CosmicPrintersProxy::cancel_job(
                &mut self.conn,
                printer_id.to_owned(),
                job_id,
            )
            .await,
        )
    }
}

pub fn socket_path() -> ClientResult<PathBuf> {
    let runtime_dir = dirs::runtime_dir().ok_or(ClientError::RuntimeDirectoryUnavailable)?;

    Ok(runtime_dir.join("com.system76.CosmicSettings"))
}

fn flatten<T>(
    result: zlink::Result<Result<T, cosmic_settings_printers_core::Error>>,
) -> ClientResult<T> {
    result
        .map_err(ClientError::Transport)?
        .map_err(ClientError::Service)
}

fn job_filter(filter: JobFilter) -> &'static str {
    match filter {
        JobFilter::Active => "active",
        JobFilter::Completed => "completed",
        JobFilter::All => "all",
    }
}

#[cfg(test)]
mod tests {
    use super::{JobFilter, job_filter};

    #[test]
    fn job_filters_match_service_values() {
        assert_eq!(job_filter(JobFilter::Active), "active");
        assert_eq!(job_filter(JobFilter::Completed), "completed");
        assert_eq!(job_filter(JobFilter::All), "all");
    }
}
