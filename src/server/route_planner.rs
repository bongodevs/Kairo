use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{Context, bail};
use serde::Serialize;

use crate::config::RateLimitConfig;
use crate::utils::locked;

const BLOCK64: u128 = 1 << 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    V4,
    V6,
}

impl Family {
    const fn bits(self) -> u32 {
        match self {
            Self::V4 => 32,
            Self::V6 => 128,
        }
    }

    const fn type_name(self) -> &'static str {
        match self {
            Self::V4 => "Inet4Address",
            Self::V6 => "Inet6Address",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Cidr {
    family: Family,
    prefix: u128,
    mask_bits: u8,
}

impl Cidr {
    fn parse(text: &str) -> anyhow::Result<Self> {
        let text = text.trim();
        let (address, mask) = match text.split_once('/') {
            Some((address, mask)) => (address.trim(), Some(mask.trim())),
            None => (text, None),
        };
        if let Ok(address) = Ipv4Addr::from_str(address) {
            return Ok(Self {
                family: Family::V4,
                prefix: u128::from(u32::from(address)),
                mask_bits: parse_mask(mask, 32)?,
            });
        }
        let address =
            Ipv6Addr::from_str(address).with_context(|| format!("invalid CIDR block '{text}'"))?;
        let mask_bits = parse_mask(mask, 128)?;
        let mask = if mask_bits == 0 { 0 } else { u128::MAX << (128 - u32::from(mask_bits)) };
        Ok(Self { family: Family::V6, prefix: u128::from(address) & mask, mask_bits })
    }

    const fn size_bits(self) -> u32 {
        self.family.bits() - self.mask_bits as u32
    }

    fn size(self) -> Option<u128> {
        let bits = self.size_bits();
        (bits < 128).then(|| 1_u128 << bits)
    }

    fn address_at(self, index: u128) -> Option<IpAddr> {
        if self.size().is_some_and(|size| index >= size) {
            return None;
        }
        Some(match self.family {
            Family::V4 => {
                IpAddr::V4(Ipv4Addr::from((self.prefix as u32).wrapping_add(index as u32)))
            }
            Family::V6 => IpAddr::V6(Ipv6Addr::from(self.prefix.wrapping_add(index).to_be_bytes())),
        })
    }
}

fn parse_mask(mask: Option<&str>, max: u8) -> anyhow::Result<u8> {
    let Some(mask) = mask else {
        return Ok(max);
    };
    let value: u8 = mask.parse().with_context(|| format!("invalid CIDR mask '{mask}'"))?;
    if value > max {
        bail!("invalid CIDR mask '{mask}'");
    }
    Ok(value)
}

#[derive(Debug, Clone)]
struct IpBlock {
    blocks: Vec<Cidr>,
    family: Family,
}

impl IpBlock {
    fn parse_all(values: &[String]) -> anyhow::Result<Self> {
        let Some(first) = values.first() else {
            bail!("no IP blocks configured");
        };
        let first = Cidr::parse(first).with_context(|| format!("invalid IP block '{first}'"))?;
        let mut blocks = vec![first];
        for value in &values[1..] {
            let block =
                Cidr::parse(value).with_context(|| format!("invalid IP block '{value}'"))?;
            if block.family != first.family {
                bail!("all IP blocks must have the same address family");
            }
            blocks.push(block);
        }
        Ok(Self { blocks, family: first.family })
    }

    fn size(&self) -> Option<u128> {
        self.blocks.iter().try_fold(0_u128, |sum, block| sum.checked_add(block.size()?))
    }

    fn at_least_block64(&self) -> bool {
        self.size().is_none_or(|size| size >= BLOCK64)
    }

    fn address_at(&self, index: u128) -> Option<IpAddr> {
        if let [block] = self.blocks.as_slice() {
            return block.address_at(index);
        }
        let mut index = index;
        for block in &self.blocks {
            let size = block.size()?;
            if index < size {
                return block.address_at(index);
            }
            index -= size;
        }
        None
    }

    fn size_decimal(&self) -> String {
        self.blocks.iter().fold(String::from("0"), |sum, block| {
            add_decimal(&sum, &pow2_decimal(block.size_bits()))
        })
    }

    const fn type_name(&self) -> &'static str {
        self.family.type_name()
    }
}

fn pow2_decimal(bits: u32) -> String {
    let mut digits = vec![1_u8];
    for _ in 0..bits {
        double(&mut digits);
    }
    decimal(digits)
}

fn double(digits: &mut Vec<u8>) {
    let mut carry = 0;
    for digit in digits.iter_mut() {
        let value = *digit * 2 + carry;
        *digit = value % 10;
        carry = value / 10;
    }
    if carry > 0 {
        digits.push(carry);
    }
}

fn add_decimal(left: &str, right: &str) -> String {
    let mut digits = Vec::new();
    let mut left = left.bytes().rev();
    let mut right = right.bytes().rev();
    let mut carry = 0;
    loop {
        let a = left.next().map(|digit| digit - b'0');
        let b = right.next().map(|digit| digit - b'0');
        if a.is_none() && b.is_none() && carry == 0 {
            break;
        }
        let value = a.unwrap_or(0) + b.unwrap_or(0) + carry;
        digits.push(value % 10);
        carry = value / 10;
    }
    if digits.is_empty() {
        digits.push(0);
    }
    decimal(digits)
}

fn decimal(digits: Vec<u8>) -> String {
    digits.iter().rev().map(|digit| char::from(b'0' + digit)).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strategy {
    RotateOnBan,
    LoadBalance,
    NanoSwitch,
    RotatingNanoSwitch,
}

impl Strategy {
    fn parse(value: &str) -> anyhow::Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "rotateonban" => Ok(Self::RotateOnBan),
            "loadbalance" => Ok(Self::LoadBalance),
            "nanoswitch" => Ok(Self::NanoSwitch),
            "rotatingnanoswitch" => Ok(Self::RotatingNanoSwitch),
            _ => bail!("Unknown strategy!"),
        }
    }

    const fn class(self) -> &'static str {
        match self {
            Self::RotateOnBan => "RotatingIpRoutePlanner",
            Self::LoadBalance => "BalancingIpRoutePlanner",
            Self::NanoSwitch => "NanoIpRoutePlanner",
            Self::RotatingNanoSwitch => "RotatingNanoIpRoutePlanner",
        }
    }
}

pub(crate) struct RoutePlanner {
    strategy: Strategy,
    block: IpBlock,
    failing: Mutex<BTreeMap<IpAddr, i64>>,
    index: AtomicU64,
    rotate_index: AtomicU64,
    nano_start: Instant,
    block_index: AtomicU64,
    block_start: AtomicU64,
}

impl RoutePlanner {
    pub(crate) fn build(config: Option<&RateLimitConfig>) -> anyhow::Result<Option<Self>> {
        let Some(config) = config else {
            return Ok(None);
        };
        if config.ip_blocks.is_empty() {
            return Ok(None);
        }
        let strategy = Strategy::parse(&config.strategy)?;
        let block = IpBlock::parse_all(&config.ip_blocks)?;
        let needs_block64 = matches!(strategy, Strategy::NanoSwitch | Strategy::RotatingNanoSwitch);
        if needs_block64 && (block.family != Family::V6 || !block.at_least_block64()) {
            bail!("the {} strategy requires an IPv6 block of at least /64", strategy.class());
        }
        for value in &config.excluded_ips {
            let _ = IpAddr::from_str(value.trim())
                .with_context(|| format!("invalid excluded IP '{value}'"))?;
        }
        Ok(Some(Self {
            strategy,
            block,
            failing: Mutex::new(BTreeMap::new()),
            index: AtomicU64::new(0),
            rotate_index: AtomicU64::new(0),
            nano_start: Instant::now(),
            block_index: AtomicU64::new(0),
            block_start: AtomicU64::new(0),
        }))
    }

    pub(crate) fn status(&self) -> Status {
        let ip_block =
            BlockStatus { kind: self.block.type_name(), size: self.block.size_decimal() };
        let details = match self.strategy {
            Strategy::RotateOnBan => {
                let index = self.index.load(Ordering::Acquire);
                let current =
                    index.checked_sub(1).and_then(|i| self.block.address_at(u128::from(i)));
                Details::RotatingIp(RotatingIpDetails {
                    ip_block,
                    failing_addresses: self.failing_addresses(),
                    rotate_index: self.rotate_index.load(Ordering::Acquire).to_string(),
                    ip_index: index.to_string(),
                    current_address: current
                        .map_or_else(|| String::from("null"), |a| format!("/{a}")),
                })
            }
            Strategy::LoadBalance => Details::Balancing(BalancingIpDetails {
                ip_block,
                failing_addresses: self.failing_addresses(),
            }),
            Strategy::NanoSwitch => Details::Nano(NanoIpDetails {
                ip_block,
                failing_addresses: self.failing_addresses(),
                current_address_index: self.nano_offset().to_string(),
            }),
            Strategy::RotatingNanoSwitch => Details::RotatingNano(RotatingNanoDetails {
                ip_block,
                failing_addresses: self.failing_addresses(),
                block_index: self.block_index.load(Ordering::Acquire).to_string(),
                current_address_index: self.block_offset().to_string(),
            }),
        };
        Status { class: self.strategy.class(), details }
    }

    pub(crate) fn free_address(&self, address: IpAddr) {
        locked(&self.failing).remove(&address);
    }

    pub(crate) fn free_all(&self) {
        locked(&self.failing).clear();
    }

    fn nano_offset(&self) -> u128 {
        self.nano_start.elapsed().as_nanos()
    }

    fn block_offset(&self) -> u128 {
        let started = u128::from(self.block_start.load(Ordering::Acquire));
        self.nano_start.elapsed().as_nanos().saturating_sub(started)
    }

    fn failing_addresses(&self) -> Vec<FailingAddress> {
        locked(&self.failing)
            .iter()
            .map(|(address, timestamp)| FailingAddress {
                failing_address: format!("/{address}"),
                failing_timestamp: *timestamp,
                failing_time: format_utc_date(*timestamp),
            })
            .collect()
    }
}

#[derive(Serialize)]
pub(crate) struct Status {
    class: &'static str,
    details: Details,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Details {
    RotatingIp(RotatingIpDetails),
    Nano(NanoIpDetails),
    RotatingNano(RotatingNanoDetails),
    Balancing(BalancingIpDetails),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RotatingIpDetails {
    ip_block: BlockStatus,
    failing_addresses: Vec<FailingAddress>,
    rotate_index: String,
    ip_index: String,
    current_address: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NanoIpDetails {
    ip_block: BlockStatus,
    failing_addresses: Vec<FailingAddress>,
    current_address_index: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RotatingNanoDetails {
    ip_block: BlockStatus,
    failing_addresses: Vec<FailingAddress>,
    block_index: String,
    current_address_index: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BalancingIpDetails {
    ip_block: BlockStatus,
    failing_addresses: Vec<FailingAddress>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BlockStatus {
    #[serde(rename = "type")]
    kind: &'static str,
    size: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FailingAddress {
    failing_address: String,
    failing_timestamp: i64,
    failing_time: String,
}

fn format_utc_date(timestamp: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let seconds = timestamp.div_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = year + i64::from(month <= 2);
    let weekday = WEEKDAYS[days.rem_euclid(7) as usize];
    format!(
        "{weekday} {} {day:02} {:02}:{:02}:{:02} UTC {year}",
        MONTHS[month as usize - 1],
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}
