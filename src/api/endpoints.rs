//! Compiled endpoint table.
//!
//! Every remote read is represented by a `static Endpoint`. Nothing outside this
//! file contains a URL path.

/// Description of a single QSS REST endpoint.
#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
    /// Also the fixture filename stem.
    pub name: &'static str,
    /// Appended to `switch.url`.
    pub path: &'static str,
    /// When false, no Bearer header is sent.
    pub auth: bool,
    /// Response cap; exceeding this returns `ApiError::TooLarge`.
    pub max_bytes: usize,
}

pub const ABOUT: &Endpoint = &Endpoint {
    name: "about",
    path: "/api/about",
    auth: false,
    max_bytes: 64 * 1024,
};

pub const SYSTEM_BOARD: &Endpoint = &Endpoint {
    name: "system_board",
    path: "/api/v2/system/board",
    auth: true,
    max_bytes: 64 * 1024,
};

pub const SYSTEM_INFO: &Endpoint = &Endpoint {
    name: "system_info",
    path: "/api/v2/system/info",
    auth: true,
    max_bytes: 64 * 1024,
};

pub const SYSTEM_SENSOR: &Endpoint = &Endpoint {
    name: "system_sensor",
    path: "/api/v2/system/sensor",
    auth: true,
    max_bytes: 64 * 1024,
};

pub const PORTS_STATISTICS: &Endpoint = &Endpoint {
    name: "ports_statistics",
    path: "/api/v2/ports/statistics",
    auth: true,
    max_bytes: 1024 * 1024,
};

pub const PORTS_STATUS: &Endpoint = &Endpoint {
    name: "ports_status",
    path: "/api/v2/ports/status",
    auth: true,
    max_bytes: 1024 * 1024,
};

pub const PORTS_DDM: &Endpoint = &Endpoint {
    name: "ports_ddm",
    path: "/api/v2/ports/ddm/status",
    auth: true,
    max_bytes: 256 * 1024,
};

pub const PORTS_CABLE: &Endpoint = &Endpoint {
    name: "ports_cable",
    path: "/api/v2/ports/cable/status",
    auth: true,
    max_bytes: 256 * 1024,
};

pub const PORTS_FEC: &Endpoint = &Endpoint {
    name: "ports_fec",
    path: "/api/v2/ports/fec",
    auth: true,
    max_bytes: 256 * 1024,
};

pub const LACP_GROUP: &Endpoint = &Endpoint {
    name: "lacp_group",
    path: "/api/v2/lacp/group/status",
    auth: true,
    max_bytes: 256 * 1024,
};

pub const LACP_INFO: &Endpoint = &Endpoint {
    name: "lacp_info",
    path: "/api/v2/lacp/info",
    auth: true,
    max_bytes: 64 * 1024,
};

pub const LLDP_NEIGHBORS: &Endpoint = &Endpoint {
    name: "lldp_neighbors",
    path: "/api/v2/lldp/neighbors/status",
    auth: true,
    max_bytes: 1024 * 1024,
};

pub const MAC_FDB: &Endpoint = &Endpoint {
    name: "mac_fdb",
    path: "/api/v2/mac/fdb/status",
    auth: true,
    max_bytes: 4 * 1024 * 1024,
};

pub const SYSTEM_SYSLOG: &Endpoint = &Endpoint {
    name: "system_syslog",
    path: "/api/v2/system/syslog",
    auth: true,
    max_bytes: 8 * 1024 * 1024,
};

/// All authenticated endpoints in a fixed order, useful for fixture capture.
pub const AUTH_ENDPOINTS: &[&Endpoint] = &[
    SYSTEM_BOARD,
    SYSTEM_INFO,
    SYSTEM_SENSOR,
    PORTS_STATISTICS,
    PORTS_STATUS,
    PORTS_DDM,
    PORTS_CABLE,
    PORTS_FEC,
    LACP_GROUP,
    LACP_INFO,
    LLDP_NEIGHBORS,
    MAC_FDB,
    SYSTEM_SYSLOG,
];

/// All endpoints (including unauthenticated) in a fixed order.
pub const ALL_ENDPOINTS: &[&Endpoint] = &[
    ABOUT,
    SYSTEM_BOARD,
    SYSTEM_INFO,
    SYSTEM_SENSOR,
    PORTS_STATISTICS,
    PORTS_STATUS,
    PORTS_DDM,
    PORTS_CABLE,
    PORTS_FEC,
    LACP_GROUP,
    LACP_INFO,
    LLDP_NEIGHBORS,
    MAC_FDB,
    SYSTEM_SYSLOG,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_names_unique() {
        let mut names = std::collections::HashSet::new();
        for ep in ALL_ENDPOINTS {
            assert!(
                names.insert(ep.name),
                "duplicate endpoint name: {}",
                ep.name
            );
        }
    }

    #[test]
    fn capture_script_covers_all_authed_endpoints() {
        let script = include_str!("../../scripts/capture-fixtures.sh");
        for ep in AUTH_ENDPOINTS {
            assert!(
                script.contains(&format!("[{}]=\"{}\"", ep.name, ep.path)),
                "capture script missing correct mapping for {} at {}",
                ep.name,
                ep.path
            );
        }
    }

    #[test]
    fn auth_endpoints_excludes_about() {
        assert!(AUTH_ENDPOINTS.iter().all(|ep| ep.auth));
        assert!(!AUTH_ENDPOINTS.iter().any(|ep| ep.name == "about"));
    }
}
