//! A small table of well-known object names (SNMPv2-MIB, IF-MIB, IP-MIB, HOST-RESOURCES-MIB and a few of net-snmp's
//! UCD-SNMP-MIB), so an address may be written `ifInOctets.2` and a browse can name what it finds. No MIB files are
//! read (that needs a C library, ADR-0018): anything not in the table is shown and written as numbers.

/// `(name, dotted OID)`. Containers (`system`, `ifTable`) are here too: they name folders of a browse.
pub const NAMES: &[(&str, &str)] = &[
    ("mib-2", "1.3.6.1.2.1"),
    ("system", "1.3.6.1.2.1.1"),
    ("sysDescr", "1.3.6.1.2.1.1.1"),
    ("sysObjectID", "1.3.6.1.2.1.1.2"),
    ("sysUpTime", "1.3.6.1.2.1.1.3"),
    ("sysContact", "1.3.6.1.2.1.1.4"),
    ("sysName", "1.3.6.1.2.1.1.5"),
    ("sysLocation", "1.3.6.1.2.1.1.6"),
    ("sysServices", "1.3.6.1.2.1.1.7"),
    ("interfaces", "1.3.6.1.2.1.2"),
    ("ifNumber", "1.3.6.1.2.1.2.1"),
    ("ifTable", "1.3.6.1.2.1.2.2"),
    ("ifEntry", "1.3.6.1.2.1.2.2.1"),
    ("ifIndex", "1.3.6.1.2.1.2.2.1.1"),
    ("ifDescr", "1.3.6.1.2.1.2.2.1.2"),
    ("ifType", "1.3.6.1.2.1.2.2.1.3"),
    ("ifMtu", "1.3.6.1.2.1.2.2.1.4"),
    ("ifSpeed", "1.3.6.1.2.1.2.2.1.5"),
    ("ifPhysAddress", "1.3.6.1.2.1.2.2.1.6"),
    ("ifAdminStatus", "1.3.6.1.2.1.2.2.1.7"),
    ("ifOperStatus", "1.3.6.1.2.1.2.2.1.8"),
    ("ifLastChange", "1.3.6.1.2.1.2.2.1.9"),
    ("ifInOctets", "1.3.6.1.2.1.2.2.1.10"),
    ("ifInUcastPkts", "1.3.6.1.2.1.2.2.1.11"),
    ("ifInNUcastPkts", "1.3.6.1.2.1.2.2.1.12"),
    ("ifInDiscards", "1.3.6.1.2.1.2.2.1.13"),
    ("ifInErrors", "1.3.6.1.2.1.2.2.1.14"),
    ("ifInUnknownProtos", "1.3.6.1.2.1.2.2.1.15"),
    ("ifOutOctets", "1.3.6.1.2.1.2.2.1.16"),
    ("ifOutUcastPkts", "1.3.6.1.2.1.2.2.1.17"),
    ("ifOutNUcastPkts", "1.3.6.1.2.1.2.2.1.18"),
    ("ifOutDiscards", "1.3.6.1.2.1.2.2.1.19"),
    ("ifOutErrors", "1.3.6.1.2.1.2.2.1.20"),
    ("ifOutQLen", "1.3.6.1.2.1.2.2.1.21"),
    ("ip", "1.3.6.1.2.1.4"),
    ("ipForwarding", "1.3.6.1.2.1.4.1"),
    ("ipDefaultTTL", "1.3.6.1.2.1.4.2"),
    ("ipInReceives", "1.3.6.1.2.1.4.3"),
    ("ipInHdrErrors", "1.3.6.1.2.1.4.4"),
    ("ipInDelivers", "1.3.6.1.2.1.4.9"),
    ("ipOutRequests", "1.3.6.1.2.1.4.10"),
    ("icmp", "1.3.6.1.2.1.5"),
    ("tcp", "1.3.6.1.2.1.6"),
    ("tcpCurrEstab", "1.3.6.1.2.1.6.9"),
    ("tcpInSegs", "1.3.6.1.2.1.6.10"),
    ("tcpOutSegs", "1.3.6.1.2.1.6.11"),
    ("udp", "1.3.6.1.2.1.7"),
    ("udpInDatagrams", "1.3.6.1.2.1.7.1"),
    ("udpOutDatagrams", "1.3.6.1.2.1.7.4"),
    ("snmp", "1.3.6.1.2.1.11"),
    ("snmpInPkts", "1.3.6.1.2.1.11.1"),
    ("snmpOutPkts", "1.3.6.1.2.1.11.2"),
    ("host", "1.3.6.1.2.1.25"),
    ("hrSystemUptime", "1.3.6.1.2.1.25.1.1"),
    ("hrSystemDate", "1.3.6.1.2.1.25.1.2"),
    ("hrSystemNumUsers", "1.3.6.1.2.1.25.1.5"),
    ("hrSystemProcesses", "1.3.6.1.2.1.25.1.6"),
    ("hrMemorySize", "1.3.6.1.2.1.25.2.2"),
    ("hrStorageDescr", "1.3.6.1.2.1.25.2.3.1.3"),
    ("hrStorageAllocationUnits", "1.3.6.1.2.1.25.2.3.1.4"),
    ("hrStorageSize", "1.3.6.1.2.1.25.2.3.1.5"),
    ("hrStorageUsed", "1.3.6.1.2.1.25.2.3.1.6"),
    ("hrProcessorLoad", "1.3.6.1.2.1.25.3.3.1.2"),
    ("ifMIB", "1.3.6.1.2.1.31"),
    ("ifName", "1.3.6.1.2.1.31.1.1.1.1"),
    ("ifInMulticastPkts", "1.3.6.1.2.1.31.1.1.1.2"),
    ("ifInBroadcastPkts", "1.3.6.1.2.1.31.1.1.1.3"),
    ("ifOutMulticastPkts", "1.3.6.1.2.1.31.1.1.1.4"),
    ("ifOutBroadcastPkts", "1.3.6.1.2.1.31.1.1.1.5"),
    ("ifHCInOctets", "1.3.6.1.2.1.31.1.1.1.6"),
    ("ifHCInUcastPkts", "1.3.6.1.2.1.31.1.1.1.7"),
    ("ifHCInMulticastPkts", "1.3.6.1.2.1.31.1.1.1.8"),
    ("ifHCInBroadcastPkts", "1.3.6.1.2.1.31.1.1.1.9"),
    ("ifHCOutOctets", "1.3.6.1.2.1.31.1.1.1.10"),
    ("ifHCOutUcastPkts", "1.3.6.1.2.1.31.1.1.1.11"),
    ("ifHCOutMulticastPkts", "1.3.6.1.2.1.31.1.1.1.12"),
    ("ifHCOutBroadcastPkts", "1.3.6.1.2.1.31.1.1.1.13"),
    ("ifHighSpeed", "1.3.6.1.2.1.31.1.1.1.15"),
    ("ifAlias", "1.3.6.1.2.1.31.1.1.1.18"),
    ("enterprises", "1.3.6.1.4.1"),
    ("laNames", "1.3.6.1.4.1.2021.10.1.2"),
    ("laLoad", "1.3.6.1.4.1.2021.10.1.3"),
    ("memTotalReal", "1.3.6.1.4.1.2021.4.5"),
    ("memAvailReal", "1.3.6.1.4.1.2021.4.6"),
    ("ssCpuUser", "1.3.6.1.4.1.2021.11.9"),
    ("ssCpuSystem", "1.3.6.1.4.1.2021.11.10"),
    ("ssCpuIdle", "1.3.6.1.4.1.2021.11.11"),
];

/// The arcs of a dotted OID; `None` unless every part is a number.
pub fn arcs_of(text: &str) -> Option<Vec<u32>> {
    text.split('.')
        .map(|p| if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) { p.parse().ok() } else { None })
        .collect()
}

/// The OID of a table name, `None` when the name is not in it.
pub fn oid_of(name: &str) -> Option<Vec<u32>> {
    NAMES.iter().find(|(n, _)| *n == name).and_then(|(_, o)| arcs_of(o))
}

/// The longest table name that is a prefix of `oid`, with the arcs left over: `ifInOctets` and `[2]` for
/// `1.3.6.1.2.1.2.2.1.10.2`.
pub fn name_of(oid: &[u32]) -> Option<(&'static str, Vec<u32>)> {
    NAMES
        .iter()
        .filter_map(|(n, o)| arcs_of(o).filter(|a| oid.starts_with(a)).map(|a| (*n, a.len())))
        .max_by_key(|(_, len)| *len)
        .map(|(n, len)| (n, oid[len..].to_vec()))
}

/// The dotted text of an OID.
pub fn dotted(oid: &[u32]) -> String {
    oid.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_is_a_valid_unique_oid() {
        for (i, (name, oid)) in NAMES.iter().enumerate() {
            assert!(arcs_of(oid).is_some_and(|a| a.len() >= 3), "{name}: {oid}");
            assert!(!NAMES[..i].iter().any(|(n, o)| n == name || o == oid), "{name} appears twice");
        }
    }

    #[test]
    fn names_resolve_both_ways() {
        assert_eq!(oid_of("sysUpTime"), Some(vec![1, 3, 6, 1, 2, 1, 1, 3]));
        assert_eq!(oid_of("nope"), None);
        let (name, rest) = name_of(&[1, 3, 6, 1, 2, 1, 2, 2, 1, 10, 2]).unwrap();
        assert_eq!((name, rest), ("ifInOctets", vec![2]));
        assert_eq!(name_of(&[1, 3, 6, 1, 4, 1, 99999, 1]), Some(("enterprises", vec![99999, 1])));
        assert_eq!(name_of(&[1, 3, 6, 1, 3]), None);
        assert_eq!(dotted(&[1, 3, 6]), "1.3.6");
    }
}
