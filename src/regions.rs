//! Static catalogs for bypass servers and Azure streaming regions.

use std::collections::HashSet;
use std::net::ToSocketAddrs;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::BypassCountry;

/// A Better xCloud bypass server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BypassServerInfo {
    /// Two letter country code.
    pub code: &'static str,
    /// Human readable label (Spanish).
    pub label: &'static str,
    /// Anycast IP used to override DNS resolution.
    pub ip: &'static str,
}

/// Bypass servers exposed to the frontend, mirroring Better xCloud.
pub const BYPASS_SERVERS: &[BypassServerInfo] = &[
    BypassServerInfo {
        code: "us",
        label: "Estados Unidos",
        ip: "143.244.47.65",
    },
    BypassServerInfo {
        code: "br",
        label: "Brasil",
        ip: "169.150.198.66",
    },
    BypassServerInfo {
        code: "jp",
        label: "Japón",
        ip: "138.199.21.239",
    },
    BypassServerInfo {
        code: "kr",
        label: "Corea del Sur",
        ip: "121.125.60.151",
    },
    BypassServerInfo {
        code: "pl",
        label: "Polonia",
        ip: "45.134.212.66",
    },
];

/// Returns the bypass IP associated with `country`, or `None` when no fixed
/// server applies.
pub fn bypass_ip_for(country: BypassCountry) -> Option<&'static str> {
    match country {
        BypassCountry::Off | BypassCountry::Custom => None,
        BypassCountry::Us => Some("143.244.47.65"),
        BypassCountry::Br => Some("169.150.198.66"),
        BypassCountry::Jp => Some("138.199.21.239"),
        BypassCountry::Kr => Some("121.125.60.151"),
        BypassCountry::Pl => Some("45.134.212.66"),
    }
}

/// An official Xbox Cloud Gaming region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AzureRegion {
    /// Full Azure region identifier.
    pub id: &'static str,
    /// Short code used by the streaming edge hostnames.
    pub short_code: &'static str,
    /// Human readable region name.
    pub display_name: &'static str,
    /// Flag emoji.
    pub flag: &'static str,
    /// Continent grouping.
    pub continent: &'static str,
    /// Host probed when measuring latency: the Azure Monitor endpoint of the
    /// region. The streaming hostnames cannot be used, because most of them
    /// share a front door near the user and hide the real distance.
    pub probe_host: &'static str,
}

/// All 19 official Better xCloud regions.
pub const AZURE_REGIONS: &[AzureRegion] = &[
    AzureRegion {
        id: "EastUS",
        short_code: "eus",
        display_name: "East US",
        flag: "🇺🇸",
        continent: "america-north",
        probe_host: "eastus.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "EastUS2",
        short_code: "eus2",
        display_name: "East US 2",
        flag: "🇺🇸",
        continent: "america-north",
        probe_host: "eastus2.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "NorthCentralUS",
        short_code: "ncus",
        display_name: "North Central US",
        flag: "🇺🇸",
        continent: "america-north",
        probe_host: "northcentralus.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "SouthCentralUS",
        short_code: "scus",
        display_name: "South Central US",
        flag: "🇺🇸",
        continent: "america-north",
        probe_host: "southcentralus.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "WestUS",
        short_code: "wus",
        display_name: "West US",
        flag: "🇺🇸",
        continent: "america-north",
        probe_host: "westus.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "WestUS2",
        short_code: "wus2",
        display_name: "West US 2",
        flag: "🇺🇸",
        continent: "america-north",
        probe_host: "westus2.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "WestUS3",
        short_code: "wus3",
        display_name: "West US 3",
        flag: "🇺🇸",
        continent: "america-north",
        probe_host: "westus3.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "MexicoCentral",
        short_code: "mxc",
        display_name: "Mexico Central",
        flag: "🇲🇽",
        continent: "america-north",
        probe_host: "mexicocentral.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "BrazilSouth",
        short_code: "brs",
        display_name: "Brazil South",
        flag: "🇧🇷",
        continent: "america-south",
        probe_host: "brazilsouth.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "ChileCentral",
        short_code: "clc",
        display_name: "Chile Central",
        flag: "🇨🇱",
        continent: "america-south",
        probe_host: "chilecentral.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "WestEurope",
        short_code: "weu",
        display_name: "West Europe",
        flag: "🇳🇱",
        continent: "europe",
        probe_host: "westeurope.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "UKSouth",
        short_code: "uks",
        display_name: "UK South",
        flag: "🇬🇧",
        continent: "europe",
        probe_host: "uksouth.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "SwedenCentral",
        short_code: "sec",
        display_name: "Sweden Central",
        flag: "🇸🇪",
        continent: "europe",
        probe_host: "swedencentral.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "JapanEast",
        short_code: "jpe",
        display_name: "Japan East",
        flag: "🇯🇵",
        continent: "asia",
        probe_host: "japaneast.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "KoreaCentral",
        short_code: "krc",
        display_name: "Korea Central",
        flag: "🇰🇷",
        continent: "asia",
        probe_host: "koreacentral.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "CentralIndia",
        short_code: "cin",
        display_name: "Central India",
        flag: "🇮🇳",
        continent: "asia",
        probe_host: "centralindia.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "SouthIndia",
        short_code: "sin",
        display_name: "South India",
        flag: "🇮🇳",
        continent: "asia",
        probe_host: "southindia.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "AustraliaEast",
        short_code: "aue",
        display_name: "Australia East",
        flag: "🇦🇺",
        continent: "australia",
        probe_host: "australiaeast.handler.control.monitor.azure.com",
    },
    AzureRegion {
        id: "AustraliaSouthEast",
        short_code: "ause",
        display_name: "Australia South East",
        flag: "🇦🇺",
        continent: "australia",
        probe_host: "australiasoutheast.handler.control.monitor.azure.com",
    },
];

const PROBES_PER_REGION: usize = 4;

/// Result of a latency probe against a single region.
#[derive(Debug, Clone, Serialize)]
pub struct RegionPingResult {
    /// Full Azure region identifier.
    pub id: String,
    /// Short code used by the streaming edge hostnames.
    pub short_code: String,
    /// Human readable region name.
    pub display_name: String,
    /// Flag emoji.
    pub flag: String,
    /// Continent grouping.
    pub continent: String,
    /// Host that was probed.
    pub probe_host: String,
    /// Measured TCP handshake latency, or `None` when the probe failed.
    pub latency_ms: Option<u32>,
}

/// Probes every region in parallel and returns the results sorted from fastest
/// to slowest, with failures last.
pub fn ping_all_regions(timeout_ms: u64) -> Vec<RegionPingResult> {
    let timeout = Duration::from_millis(timeout_ms);

    let mut results = std::thread::scope(|scope| {
        let handles: Vec<_> = AZURE_REGIONS
            .iter()
            .map(|region| {
                scope.spawn(move || RegionPingResult {
                    id: region.id.to_string(),
                    short_code: region.short_code.to_string(),
                    display_name: region.display_name.to_string(),
                    flag: region.flag.to_string(),
                    continent: region.continent.to_string(),
                    probe_host: region.probe_host.to_string(),
                    latency_ms: measure_latency(region.probe_host, timeout),
                })
            })
            .collect();

        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect::<Vec<_>>()
    });

    results.sort_by_key(|result| match result.latency_ms {
        Some(latency) => (0u8, latency),
        None => (1u8, u32::MAX),
    });
    results
}

fn order_probe_addrs(
    addrs: impl IntoIterator<Item = std::net::SocketAddr>,
) -> Vec<std::net::SocketAddr> {
    let mut ordered: Vec<std::net::SocketAddr> = addrs.into_iter().collect();
    ordered.sort_by_key(|addr| if addr.is_ipv4() { 0u8 } else { 1u8 });
    let mut seen = HashSet::new();
    ordered.retain(|addr| seen.insert(*addr));
    ordered
}

/// The best of a few handshakes, as a single one often meets a busy moment.
fn measure_latency(host: &str, timeout: Duration) -> Option<u32> {
    let addrs = order_probe_addrs((host, 443).to_socket_addrs().ok()?);
    addrs.into_iter().take(2).find_map(|addr| {
        let mut best = handshake(&addr, timeout)?;
        for _ in 1..PROBES_PER_REGION {
            best = handshake(&addr, timeout).map_or(best, |time| best.min(time));
        }
        Some(best.as_millis().min(u32::MAX as u128) as u32)
    })
}

fn handshake(addr: &std::net::SocketAddr, timeout: Duration) -> Option<Duration> {
    let started = Instant::now();
    std::net::TcpStream::connect_timeout(addr, timeout).ok()?;
    Some(started.elapsed())
}

/// JSON payload describing every static catalog exposed to the frontend.
pub fn catalog_json() -> serde_json::Value {
    serde_json::json!({
        "bypass_servers": BYPASS_SERVERS,
        "azure_regions": AZURE_REGIONS,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_ids_are_unique_and_complete() {
        assert_eq!(AZURE_REGIONS.len(), 19);
        let ids: HashSet<_> = AZURE_REGIONS.iter().map(|region| region.id).collect();
        assert_eq!(ids.len(), AZURE_REGIONS.len());

        let short_codes: HashSet<_> = AZURE_REGIONS
            .iter()
            .map(|region| region.short_code)
            .collect();
        assert_eq!(short_codes.len(), AZURE_REGIONS.len());

        let probe_hosts: HashSet<_> = AZURE_REGIONS
            .iter()
            .map(|region| region.probe_host)
            .collect();
        assert_eq!(probe_hosts.len(), AZURE_REGIONS.len());
    }

    #[test]
    fn probe_hosts_follow_the_expected_pattern() {
        for region in AZURE_REGIONS {
            assert_eq!(
                region.probe_host,
                format!(
                    "{}.handler.control.monitor.azure.com",
                    region.id.to_lowercase()
                )
            );
        }
    }

    #[test]
    fn latency_is_measured_only_where_someone_answers() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let timeout = Duration::from_millis(500);
        assert!(handshake(&addr, timeout).is_some());
        drop(server);
        assert!(handshake(&addr, timeout).is_none());
    }

    #[test]
    fn bypass_servers_match_config_countries() {
        assert_eq!(BYPASS_SERVERS.len(), 5);
        assert_eq!(bypass_ip_for(BypassCountry::Us), Some("143.244.47.65"));
        assert_eq!(bypass_ip_for(BypassCountry::Br), Some("169.150.198.66"));
        assert_eq!(bypass_ip_for(BypassCountry::Jp), Some("138.199.21.239"));
        assert_eq!(bypass_ip_for(BypassCountry::Kr), Some("121.125.60.151"));
        assert_eq!(bypass_ip_for(BypassCountry::Pl), Some("45.134.212.66"));
        assert_eq!(bypass_ip_for(BypassCountry::Off), None);
        assert_eq!(bypass_ip_for(BypassCountry::Custom), None);
    }

    #[test]
    fn order_probe_addrs_prefers_ipv4_and_deduplicates() {
        use std::net::SocketAddr;

        let v6_first: SocketAddr = "[::1]:443".parse().unwrap();
        let v4: SocketAddr = "192.0.2.1:443".parse().unwrap();
        let v6_second: SocketAddr = "[2001:db8::1]:443".parse().unwrap();

        assert!(v6_first.is_ipv6() && v6_second.is_ipv6() && v4.is_ipv4());

        let ordered = order_probe_addrs([v6_first, v4, v6_first, v6_second]);
        assert_eq!(ordered, vec![v4, v6_first, v6_second]);
        assert!(ordered[0].is_ipv4());
        assert_eq!(ordered.len(), 3);
    }

    #[test]
    fn catalog_json_contains_both_catalogs() {
        let catalog = catalog_json();
        assert_eq!(catalog["bypass_servers"].as_array().unwrap().len(), 5);
        assert_eq!(catalog["azure_regions"].as_array().unwrap().len(), 19);
        assert_eq!(catalog["azure_regions"][0]["id"], "EastUS");
        assert_eq!(catalog["bypass_servers"][0]["code"], "us");
    }
}
