//! Syslog collector and check-time response parser.

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct SyslogEntry {
    #[serde(
        default,
        rename = "Time",
        alias = "Timestamp",
        alias = "Date",
        alias = "time"
    )]
    pub time: Option<super::LenientString>,
    #[serde(default, rename = "Level", alias = "Severity", alias = "Type")]
    pub severity: Option<super::LenientString>,
    #[serde(
        default,
        rename = "Message",
        alias = "Desc",
        alias = "Description",
        alias = "Content"
    )]
    pub message: Option<super::LenientString>,
}

pub(crate) fn parse_syslog(bytes: &[u8]) -> Result<Vec<SyslogEntry>, String> {
    match super::parse_endpoint::<Vec<SyslogEntry>>(bytes) {
        Ok(entries) => Ok(entries),
        Err(first) => match super::parse_endpoint::<Vec<super::Keyed<SyslogEntry>>>(bytes) {
            Ok(entries) => Ok(entries.into_iter().map(|entry| entry.val).collect()),
            Err(second) => Err(format!("{first}; keyed response: {second}")),
        },
    }
}
