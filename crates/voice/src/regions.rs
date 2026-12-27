//! Voice region ranking, as Discord's client does it before a call: fetch the
//! regions' test servers (`https://latency.discord.media/rtc?v=2`, nearest by
//! geography first), time a UDP ping to each, and send the regions fastest
//! first as `preferred_regions` in the gateway's voice state update. Discord
//! puts a call whose channel has no fixed region on the first of them; a
//! client that sends none gets a server chosen without it (Western Europe from
//! the Gulf, 130 ms away instead of Dubai's 8).
//!
//! The ping is the voice server's own (see [`ping_request`]): `0x1337CAFE`
//! and a sequence number, answered with `0x1337F00D` and the same sequence.

use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::Instant;

/// Where the client fetches the regions to test (`v=2` gives each address a port).
pub const LATENCY_URL: &str = "https://latency.discord.media/rtc?v=2";
/// Pings sent to each address; the fastest answer counts.
const ROUNDS: u32 = 3;
const ROUND_GAP: Duration = Duration::from_millis(100);
/// How long the last ping may take to come back.
const ANSWER_WAIT: Duration = Duration::from_millis(1500);
/// At most this many addresses are tested (the list has 5 regions × 5).
const MAX_ADDRESSES: usize = 64;

/// One region from the latency list: its name and test servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub name: String,
    pub addresses: Vec<SocketAddr>,
}

/// The latency list (`[{"region": "dubai", "ips": ["104.29.151.4:19299", …]}, …]`).
/// Addresses without a port, or that don't parse, are skipped.
pub fn parse_regions(list: &serde_json::Value) -> Vec<Region> {
    let Some(list) = list.as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|region| {
            let name = region["region"]
                .as_str()
                .filter(|n| !n.is_empty())?
                .to_string();
            let addresses: Vec<SocketAddr> = region["ips"]
                .as_array()?
                .iter()
                .filter_map(|ip| ip.as_str()?.parse().ok())
                .collect();
            (!addresses.is_empty()).then_some(Region { name, addresses })
        })
        .collect()
}

/// Discord's UDP ping: `0x1337CAFE` (big endian) and a sequence (little endian).
pub(crate) fn ping_request(sequence: u32) -> [u8; 8] {
    let mut packet = [0x13, 0x37, 0xca, 0xfe, 0, 0, 0, 0];
    packet[4..].copy_from_slice(&sequence.to_le_bytes());
    packet
}

/// The sequence of a ping's answer (`0x1337F00D` and the sequence it echoes).
pub(crate) fn ping_answer(packet: &[u8]) -> Option<u32> {
    match packet {
        [0x13, 0x37, 0xf0, 0x0d, a, b, c, d] => Some(u32::from_le_bytes([*a, *b, *c, *d])),
        _ => None,
    }
}

/// The regions' names, fastest first; regions that never answered are left out.
/// Empty when nothing answered (no network, or UDP blocked).
pub async fn rank(regions: &[Region]) -> Vec<String> {
    let times = measure(regions).await;
    let mut ranked: Vec<(Duration, &Region)> = regions
        .iter()
        .zip(times)
        .filter_map(|(region, rtt)| Some((rtt?, region)))
        .collect();
    // A stable sort keeps the list's geographic order between equal times.
    ranked.sort_by_key(|(rtt, _)| *rtt);
    for (rtt, region) in &ranked {
        log::info!(
            "voice regions: {} answered in {} ms",
            region.name,
            rtt.as_millis()
        );
    }
    ranked.into_iter().map(|(_, r)| r.name.clone()).collect()
}

/// Each region's fastest answer (`None`: it never answered).
pub async fn measure(regions: &[Region]) -> Vec<Option<Duration>> {
    let targets: Vec<(usize, SocketAddr)> = regions
        .iter()
        .enumerate()
        .flat_map(|(region, r)| r.addresses.iter().map(move |a| (region, *a)))
        .take(MAX_ADDRESSES)
        .collect();
    if targets.is_empty() {
        return vec![None; regions.len()];
    }
    let mut best: Vec<Option<Duration>> = vec![None; regions.len()];
    let (v4, v6) = (bind("0.0.0.0:0").await, bind("[::]:0").await);
    let socket_for = |address: &SocketAddr| {
        if address.is_ipv4() {
            v4.as_ref()
        } else {
            v6.as_ref()
        }
    };
    // sent[round * targets + target]: when that ping went out.
    let mut sent: Vec<Option<Instant>> = vec![None; ROUNDS as usize * targets.len()];
    let mut next_round = Instant::now();
    let mut round = 0;
    let mut deadline = Instant::now() + ROUND_GAP * ROUNDS + ANSWER_WAIT;
    loop {
        if round < ROUNDS && Instant::now() >= next_round {
            for (index, (_, address)) in targets.iter().enumerate() {
                let sequence = round * targets.len() as u32 + index as u32;
                if let Some(socket) = socket_for(address)
                    && socket
                        .send_to(&ping_request(sequence), address)
                        .await
                        .is_ok()
                {
                    sent[sequence as usize] = Some(Instant::now());
                }
            }
            round += 1;
            next_round = Instant::now() + ROUND_GAP;
            if round == ROUNDS {
                deadline = Instant::now() + ANSWER_WAIT;
            }
        }
        let wake = if round < ROUNDS {
            next_round.min(deadline)
        } else {
            deadline
        };
        let received = tokio::select! {
            r = answer(v4.as_ref()) => Some(r),
            r = answer(v6.as_ref()) => Some(r),
            _ = tokio::time::sleep_until(wake) => None,
        };
        let arrived = Instant::now();
        if let Some((sequence, from)) = received
            && let Some(Some(at)) = sent.get(sequence as usize)
            && let Some(&(region, address)) = targets.get(sequence as usize % targets.len().max(1))
            && address == from
        {
            let rtt = arrived.saturating_duration_since(*at);
            let entry = &mut best[region];
            *entry = Some(entry.map_or(rtt, |b| b.min(rtt)));
        }
        if arrived >= deadline && round == ROUNDS {
            break;
        }
    }
    best
}

async fn bind(address: &str) -> Option<UdpSocket> {
    UdpSocket::bind(address).await.ok()
}

/// The next ping answer on `socket`: its sequence and sender. Never, without a socket.
async fn answer(socket: Option<&UdpSocket>) -> (u32, SocketAddr) {
    let Some(socket) = socket else {
        return std::future::pending().await;
    };
    let mut packet = [0u8; 64];
    loop {
        // A send to an unreachable address can fail the next receive (Windows); go on.
        if let Ok((length, from)) = socket.recv_from(&mut packet).await
            && let Some(sequence) = ping_answer(&packet[..length])
        {
            return (sequence, from);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_the_latency_list() {
        let list = json!([
            {"region": "dubai", "ips": ["104.29.151.4:19299", "104.29.139.242:19328"]},
            {"region": "india", "ips": ["104.29.138.209", "not an address"]},
            {"region": "", "ips": ["1.2.3.4:5"]},
            {"region": "warsaw", "ips": ["[2001:db8::1]:50001"]},
        ]);
        assert_eq!(
            parse_regions(&list),
            vec![
                Region {
                    name: "dubai".into(),
                    addresses: vec![
                        "104.29.151.4:19299".parse().unwrap(),
                        "104.29.139.242:19328".parse().unwrap()
                    ]
                },
                Region {
                    name: "warsaw".into(),
                    addresses: vec!["[2001:db8::1]:50001".parse().unwrap()]
                },
            ]
        );
        assert!(parse_regions(&json!({"region": "dubai"})).is_empty());
    }

    #[test]
    fn ping_packets_are_discords() {
        assert_eq!(ping_request(7), [0x13, 0x37, 0xca, 0xfe, 7, 0, 0, 0]);
        assert_eq!(ping_answer(&[0x13, 0x37, 0xf0, 0x0d, 7, 0, 0, 0]), Some(7));
        assert_eq!(ping_answer(&[0x13, 0x37, 0xca, 0xfe, 7, 0, 0, 0]), None);
        assert_eq!(ping_answer(&[0x13, 0x37, 0xf0, 0x0d, 7, 0, 0]), None);
    }

    /// A test server that answers each ping after `delay`.
    async fn server(delay: Duration) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut packet = [0u8; 64];
            while let Ok((length, from)) = socket.recv_from(&mut packet).await {
                if length == 8 && packet[..4] == [0x13, 0x37, 0xca, 0xfe] {
                    packet[2..4].copy_from_slice(&[0xf0, 0x0d]);
                    tokio::time::sleep(delay).await;
                    let _ = socket.send_to(&packet[..8], from).await;
                }
            }
        });
        address
    }

    #[tokio::test]
    async fn ranks_fastest_first_and_drops_the_silent() {
        let slow = server(Duration::from_millis(120)).await;
        let fast = server(Duration::ZERO).await;
        // Bound and never read: no answer.
        let silent_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let silent = silent_socket.local_addr().unwrap();
        let regions = vec![
            Region {
                name: "far".into(),
                addresses: vec![slow],
            },
            Region {
                name: "quiet".into(),
                addresses: vec![silent],
            },
            Region {
                name: "near".into(),
                addresses: vec![silent, fast],
            },
        ];
        assert_eq!(
            rank(&regions).await,
            vec!["near".to_string(), "far".to_string()]
        );
        assert!(rank(&[]).await.is_empty());
    }
}
