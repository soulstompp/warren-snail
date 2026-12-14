//! 18.6's seeded hash of a hash partition's key: each key's type's extended hash support function
//! given the partition seed, the keys' hashes combined, a NULL passed over; a row lies in the
//! partition whose remainder its hash leaves of the modulus.

use crate::catalog::ColumnType;
use crate::composed::{Composed, Item};
use crate::{Error, Result};

/// The seed 18.6 hands each key's hash function.
pub const PARTITION_SEED: u64 = 0x7A5B_2236_7996_DCFD;

fn mix(a: &mut u32, b: &mut u32, c: &mut u32) {
    *a = a.wrapping_sub(*c);
    *a ^= c.rotate_left(4);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= a.rotate_left(6);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= b.rotate_left(8);
    *b = b.wrapping_add(*a);
    *a = a.wrapping_sub(*c);
    *a ^= c.rotate_left(16);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= a.rotate_left(19);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= b.rotate_left(4);
    *b = b.wrapping_add(*a);
}

fn last(a: &mut u32, b: &mut u32, c: &mut u32) {
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(14));
    *a ^= *c;
    *a = a.wrapping_sub(c.rotate_left(11));
    *b ^= *a;
    *b = b.wrapping_sub(a.rotate_left(25));
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(16));
    *a ^= *c;
    *a = a.wrapping_sub(c.rotate_left(4));
    *b ^= *a;
    *b = b.wrapping_sub(a.rotate_left(14));
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(24));
}

fn seeded(len: u32, seed: u64) -> (u32, u32, u32) {
    let start = 0x9e37_79b9u32.wrapping_add(len).wrapping_add(3_923_095);
    let (mut a, mut b, mut c) = (start, start, start);
    if seed != 0 {
        a = a.wrapping_add((seed >> 32) as u32);
        b = b.wrapping_add(seed as u32);
        mix(&mut a, &mut b, &mut c);
    }
    (a, b, c)
}

/// hash_bytes_extended: bytes hashed under a seed.
pub fn bytes(k: &[u8], seed: u64) -> u64 {
    let (mut a, mut b, mut c) = seeded(k.len() as u32, seed);
    let word = |w: &[u8]| w.iter().enumerate().fold(0u32, |s, (i, x)| s.wrapping_add(u32::from(*x) << (8 * i)));
    let mut rest = k;
    while rest.len() >= 12 {
        a = a.wrapping_add(word(&rest[0..4]));
        b = b.wrapping_add(word(&rest[4..8]));
        c = c.wrapping_add(word(&rest[8..12]));
        mix(&mut a, &mut b, &mut c);
        rest = &rest[12..];
    }
    // The last bytes, the lowest byte of c kept for the length.
    for (i, x) in rest.iter().enumerate() {
        let x = u32::from(*x);
        match i {
            0..=3 => a = a.wrapping_add(x << (8 * i)),
            4..=7 => b = b.wrapping_add(x << (8 * (i - 4))),
            _ => c = c.wrapping_add(x << (8 * (i - 7))),
        }
    }
    last(&mut a, &mut b, &mut c);
    (u64::from(b) << 32) | u64::from(c)
}

/// hash_bytes_uint32_extended: a 32-bit value hashed under a seed.
pub fn uint32(k: u32, seed: u64) -> u64 {
    let (mut a, mut b, mut c) = seeded(4, seed);
    a = a.wrapping_add(k);
    last(&mut a, &mut b, &mut c);
    (u64::from(b) << 32) | u64::from(c)
}

/// hashint8extended: the high half folded into the low one, its sign deciding how.
pub fn int8(v: i64, seed: u64) -> u64 {
    let (lo, hi) = (v as u32, (v >> 32) as u32);
    uint32(lo ^ if v >= 0 { hi } else { !hi }, seed)
}

/// hashfloat8extended: zero of either sign the seed itself, every NaN one.
pub fn float8(v: f64, seed: u64) -> u64 {
    if v == 0.0 {
        return seed;
    }
    let v = if v.is_nan() { f64::from_bits(0x7ff8_0000_0000_0000) } else { v };
    bytes(&v.to_le_bytes(), seed)
}

/// hash_combine64: a row's hash so far, and a key's.
pub fn combine(a: u64, b: u64) -> u64 {
    a ^ b
        .wrapping_add(0x49a0_f4dd_15e5_a8e3)
        .wrapping_add(a << 54)
        .wrapping_add(a >> 7)
}

/// A key's hash of type `ty` from its value as its type's output writes it, under the seed: the
/// type's extended hash support function as 18.6's hash operator class calls it. Refused where
/// the type has none, as 18.6 refuses an array of such an element.
pub fn key(ty: ColumnType, text: &str, seed: u64) -> Result<u64> {
    use crate::scalars::{scalar_parse, unsigned_of};
    use ColumnType as T;
    let number = |s: &str| -> Result<i64> {
        s.parse::<i64>().map_err(|_| Error::new(format!("{s} is not a whole number")))
    };
    Ok(match ty {
        T::Int2 | T::Int4 => uint32(number(text)? as i32 as u32, seed),
        T::Int8 => int8(number(text)?, seed),
        T::Oid | T::Xid | T::Cid | T::Reg(..) => {
            uint32(unsigned_of(scalar_parse(ty, text)?, 32) as u32, seed)
        }
        T::Xid8 | T::PgLsn | T::Oid8 => int8(unsigned_of(scalar_parse(ty, text)?, 64) as i64, seed),
        T::Boolean => uint32(u32::from(text == "t" || text == "true"), seed),
        T::Char => uint32(unsigned_of(scalar_parse(ty, text)?, 8) as u8 as i8 as i32 as u32, seed),
        T::Float4 => match text {
            "NaN" => float8(f64::NAN, seed),
            _ => float8(f64::from(float(text)? as f32), seed),
        },
        T::Float8 => float8(float(text)?, seed),
        T::Numeric { .. } | T::NumericText(_) => numeric(text, seed),
        T::Text(_) | T::Name => bytes(text.as_bytes(), seed),
        T::Bpchar(_) => bytes(text.trim_end_matches(' ').as_bytes(), seed),
        T::Bytes => bytes(&hex(text.strip_prefix("\\x").unwrap_or(text))?, seed),
        T::Uuid => bytes(&hex(&text.replace('-', ""))?, seed),
        T::Macaddr => bytes(&unsigned_of(scalar_parse(ty, text)?, 48).to_be_bytes()[2..], seed),
        T::Macaddr8 => bytes(&unsigned_of(scalar_parse(ty, text)?, 64).to_be_bytes(), seed),
        T::Tid => {
            let (block, offset) = crate::scalars::tid_parts(scalar_parse(ty, text)?);
            let mut b = Vec::with_capacity(6);
            b.extend_from_slice(&((block >> 16) as u16).to_le_bytes());
            b.extend_from_slice(&(block as u16).to_le_bytes());
            b.extend_from_slice(&offset.to_le_bytes());
            bytes(&b, seed)
        }
        T::Date => {
            let d = scalar_parse(ty, text)? as i32;
            let d = if d == i32::MIN || d == i32::MAX { d } else { d - EPOCH_DAYS };
            uint32(d as u32, seed)
        }
        T::Time(_) => int8(scalar_parse(ty, text)?, seed),
        T::Timetz(_) => {
            let (time, zone) = crate::scalars::timetz_parts(scalar_parse(ty, text)?);
            int8(time, seed) ^ uint32(zone as u32, seed)
        }
        T::Timestamp(_) | T::Timestamptz | T::TimestamptzRounded(_) => {
            let t = scalar_parse(ty, text)?;
            int8(if t == i64::MIN || t == i64::MAX { t } else { t - EPOCH_MICROS }, seed)
        }
        T::Interval { .. } => {
            let v = crate::times::interval_in(text, crate::times::INTERVAL_FULL_RANGE, None)?;
            let days = i128::from(v.months) * 30 + i128::from(v.days);
            let span = i128::from(v.micros) + days * i128::from(crate::times::MICROS_PER_DAY);
            int8(span as i64, seed)
        }
        T::Textual(crate::textual::Textual::Jsonb) => crate::jsonb::hashed(text, seed)?,
        T::Textual(crate::textual::Textual::Inet | crate::textual::Textual::Cidr) => {
            bytes(&crate::inet::inet_hashed(text), seed)
        }
        T::Textual(crate::textual::Textual::Aclitem) => {
            let (grantee, grantor, privileges) = crate::textual::aclitem_parse(text)?;
            let sum = privileges
                .wrapping_add(u64::from(grantee))
                .wrapping_add(u64::from(grantor)) as u32;
            if seed == 0 {
                u64::from(sum)
            } else {
                uint32(sum, seed)
            }
        }
        T::Composed(r) => match r.def() {
            Composed::Enum { name, .. } => {
                let label = crate::oids::Object::Label(crate::oids::full(name), text.to_string());
                let oid = crate::oids::held_oid(&label)?.ok_or_else(|| {
                    Error::new(format!("{text} is no label of the enum {name} the file holds"))
                })?;
                uint32(oid, seed)
            }
            _ => item(ty, &crate::composed::text_in(ty, text)?, seed)?,
        },
        other => return Err(no_hash(other)),
    })
}

/// 18.6's refusal of a value whose type has no extended hash function.
fn no_hash(ty: ColumnType) -> Error {
    Error::new(format!(
        "could not identify an extended hash function for type {}",
        ty.pg_name()
    ))
}

/// Days from 1970-01-01 to 2000-01-01, the epoch 18.6 counts a date from.
const EPOCH_DAYS: i32 = 10_957;

/// Microseconds from 1970-01-01 to 2000-01-01, the epoch 18.6 counts an instant from.
const EPOCH_MICROS: i64 = 946_684_800_000_000;

/// A part of a composed value hashed as its type's extended hash function hashes it: an array's
/// and a record's parts folded in turn, a NULL as 0; a range's flags, then its bounds; a
/// multirange's ranges folded as an array's elements.
fn item(ty: ColumnType, it: &Item, seed: u64) -> Result<u64> {
    let fold = |h: u64, part: u64| (h << 5).wrapping_sub(h).wrapping_add(part);
    let ColumnType::Composed(r) = ty else {
        return match it {
            Item::Null => Ok(0),
            Item::Scalar(d) => key(ty, &crate::composed::scalar_out(ty, d), seed),
            _ => Err(no_hash(ty)),
        };
    };
    Ok(match (r.def(), it) {
        (_, Item::Null) => 0,
        (_, Item::Scalar(d)) => key(ty, &crate::composed::scalar_out(ty, d), seed)?,
        (Composed::Vector { element: ColumnType::Oid }, Item::Array { elements, .. }) => {
            let mut b = Vec::with_capacity(4 * elements.len());
            for e in elements {
                let Item::Scalar(d) = e else { return Err(no_hash(ty)) };
                let text = crate::composed::scalar_out(ColumnType::Oid, d);
                let v = crate::scalars::scalar_parse(ColumnType::Oid, &text)?;
                b.extend_from_slice(&(crate::scalars::unsigned_of(v, 32) as u32).to_le_bytes());
            }
            bytes(&b, seed)
        }
        (
            Composed::Array { element, .. } | Composed::Vector { element },
            Item::Array { elements, .. },
        ) => {
            let mut h = 1u64;
            for e in elements {
                h = fold(h, item(*element, e, seed)?);
            }
            h
        }
        (Composed::Record { fields, .. }, Item::Record(parts)) => {
            let mut h = 0u64;
            for (f, p) in fields.iter().zip(parts) {
                h = fold(h, item(f.ty, p, seed)?);
            }
            h
        }
        (Composed::Range { subtype, .. }, Item::Range { .. }) => range(*subtype, it, seed)?,
        (Composed::Multirange { range: of, .. }, Item::Multirange(ranges)) => {
            let ColumnType::Composed(rr) = of else { return Err(no_hash(ty)) };
            let Composed::Range { subtype, .. } = rr.def() else { return Err(no_hash(ty)) };
            let mut h = 1u64;
            for r in ranges {
                h = fold(h, range(*subtype, r, seed)?);
            }
            h
        }
        _ => return Err(no_hash(ty)),
    })
}

/// A range hashed as hash_range_extended hashes it: its flags, its lower bound's hash, each half
/// turned one bit, then its upper bound's.
fn range(subtype: ColumnType, it: &Item, seed: u64) -> Result<u64> {
    use crate::composed::{EMPTY, LB_INF, UB_INF};
    let Item::Range { flags, lower, upper } = it else {
        return Err(no_hash(subtype));
    };
    let bound = |b: &Option<Box<Item>>, none: u8| -> Result<u64> {
        match b {
            Some(b) if flags & (EMPTY | none) == 0 => item(subtype, b, seed),
            _ => Ok(0),
        }
    };
    let mut h = uint32(u32::from(*flags), seed) ^ bound(lower, LB_INF)?;
    h = ((h << 1) & 0xffff_fffe_ffff_fffe) | ((h >> 31) & 0x1_0000_0001);
    Ok(h ^ bound(upper, UB_INF)?)
}

/// hash_numeric_extended over a numeric's text: its base-10000 digits with the zeros at either
/// end left off, the weight of the first folded in; NaN and the infinities the seed, zero one
/// less.
fn numeric(text: &str, seed: u64) -> u64 {
    let t = text.trim_start_matches('-');
    if !t.starts_with(|c: char| c.is_ascii_digit()) {
        return seed;
    }
    let (whole, frac) = t.split_once('.').unwrap_or((t, ""));
    let lead = (4 - whole.len() % 4) % 4;
    let whole = format!("{}{whole}", "0".repeat(lead));
    let frac = format!("{frac}{}", "0".repeat((4 - frac.len() % 4) % 4));
    let digits: Vec<u16> = whole
        .as_bytes()
        .chunks(4)
        .chain(frac.as_bytes().chunks(4))
        .map(|g| g.iter().fold(0u16, |s, d| s * 10 + u16::from(d - b'0')))
        .collect();
    let mut weight = (whole.len() / 4) as i64 - 1;
    let Some(first) = digits.iter().position(|d| *d != 0) else {
        return seed.wrapping_sub(1);
    };
    weight -= first as i64;
    let last = digits.iter().rposition(|d| *d != 0).unwrap_or(first);
    let b: Vec<u8> = digits[first..=last].iter().flat_map(|d| d.to_le_bytes()).collect();
    bytes(&b, seed) ^ weight as u64
}

fn float(s: &str) -> Result<f64> {
    match s {
        "Infinity" => Ok(f64::INFINITY),
        "-Infinity" => Ok(f64::NEG_INFINITY),
        "NaN" => Ok(f64::NAN),
        _ => s.parse::<f64>().map_err(|_| Error::new(format!("{s} is not a float"))),
    }
}

fn hex(s: &str) -> Result<Vec<u8>> {
    (0..s.len() / 2)
        .map(|i| {
            u8::from_str_radix(&s[2 * i..2 * i + 2], 16)
                .map_err(|_| Error::new(format!("{s} is not hexadecimal")))
        })
        .collect()
}

/// A key's type, its value, and the collator of a nondeterministic collation it is keyed under.
pub type Keyed<'a> = (ColumnType, Option<&'a str>, Option<&'a crate::collations::Collator>);

/// A row's hash over its keys, each of its type, NULL passed over, as 18.6's
/// compute_partition_hash_value combines them; a text under a nondeterministic collation hashed by
/// the bytes its collator keys it by, as hashtextextended and hashbpcharextended hash it.
pub fn row(keys: &[Keyed]) -> Result<u64> {
    let mut h = 0u64;
    for (ty, v, by) in keys {
        let Some(v) = v else { continue };
        let k = match (by, ty) {
            (Some(c), ColumnType::Bpchar(_)) => {
                bytes(&c.key(v.trim_end_matches(' ').as_bytes()), PARTITION_SEED)
            }
            (Some(c), ColumnType::Text(_)) => bytes(&c.key(v.as_bytes()), PARTITION_SEED),
            _ => key(*ty, v, PARTITION_SEED)?,
        };
        h = combine(h, k);
    }
    Ok(h)
}

/// Whether a row's keys lie in the hash partition of `modulus` and `remainder`, as
/// satisfies_hash_partition answers.
pub fn satisfies(keys: &[Keyed], modulus: i32, remainder: i32) -> Result<bool> {
    Ok(row(keys)? % modulus as u64 == remainder as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ColumnType as T;

    /// Each type's extended hash under the partition seed, held to what 18.6's own function gave.
    #[test]
    fn each_type_hashes_as_postgresql_does() {
        let s = PARTITION_SEED;
        let cases: [(ColumnType, &str, i64); 15] = [
            (T::Int2, "-7", -7298374200968567817),
            (T::Int4, "5", -2840406021921404358),
            (T::Int4, "-123456", -2367713253115567299),
            (T::Int8, "9000000000", 4159536986464298896),
            (T::Int8, "-9000000000", -3065023499747399874),
            (T::Oid, "4242", 7201859438508582749),
            (T::Boolean, "t", 5968994663651403477),
            (T::Float4, "1.5", -2826383321045882978),
            (T::Float4, "NaN", -6475869854796787835),
            (T::Float8, "-0", 8816678312871386365),
            (T::Float8, "3.25", 6145311734736201557),
            (T::Text(None), "", -5700645584453517373),
            (T::Text(None), "warren snail line seven", -2246050820197199112),
            (T::Bpchar(Some(4)), "ab  ", 596009030900183869),
            (T::Uuid, "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", 424513190990560493),
        ];
        for (ty, v, want) in cases {
            assert_eq!(key(ty, v, s).unwrap() as i64, want, "{} {v}", ty.pg_name());
        }
    }


    /// Every other type with a hash operator class, each value's extended hash under the partition
    /// seed held to what 18.6's own function gave (`p31/h2.out`, `h3.out`, `h4.out`).
    #[test]
    fn every_hash_class_hashes_as_postgresql_does() {
        use crate::composed::{built_in, type_of, Composed, Field};
        use crate::textual::Textual;
        let s = PARTITION_SEED;
        let num = T::NumericText(None);
        let interval = T::Interval {
            range: crate::times::INTERVAL_FULL_RANGE,
            precision: None,
        };
        let record = type_of(Composed::Record {
            name: "hco".into(),
            fields: vec![Field::new("a", T::Int4), Field::new("b", T::Text(None))],
        });
        let int4range = built_in("int4range").unwrap();
        let arr = |element: ColumnType| type_of(Composed::Array { element, domain: None });
        let cases: Vec<(ColumnType, &str, i64)> = vec![
            (num, "0", 8816678312871386364),
            (num, "0.000", 8816678312871386364),
            (num, "1", -3231555093127941538),
            (num, "-1", -3231555093127941538),
            (num, "12345.678", -4016348884958903928),
            (num, "0.0001", 3231555093127941537),
            (num, "0.00012", 3073084697884637736),
            (num, "100000000", -3231555093127941540),
            (num, "-98765432109876543210.0123456789", -6780539583606045522),
            (num, "NaN", 8816678312871386365),
            (num, "-Infinity", 8816678312871386365),
            (num, "10000", -3231555093127941537),
            (num, "0.00000000000000000001", 3231555093127941541),
            (num, "3.14159", 2105151782721383526),
            (T::Numeric { precision: 10, scale: 3 }, "12345.678", -4016348884958903928),
            (T::Date, "2000-01-01", -4403592609991167795),
            (T::Date, "1970-01-01", -7791128061482025433),
            (T::Date, "2026-12-03", 839479435432764097),
            (T::Date, "1999-12-31", -5017072347659237694),
            (T::Date, "infinity", -6050265599104649060),
            (T::Date, "-infinity", 4938542303000433043),
            (T::Date, "4713-01-01 BC", 1721047049352616190),
            (T::Time(None), "00:00:00", -4403592609991167795),
            (T::Time(None), "12:34:56.789012", -188368993302954488),
            (T::Time(None), "24:00:00", 1510475873825010920),
            (T::Time(None), "23:59:59.999999", 9209345884917619299),
            (T::Timetz(None), "00:00:00+00", 0),
            (T::Timetz(None), "12:34:56.789-05:30", 834446189009907444),
            (T::Timetz(None), "24:00:00+14", 3676655589212645008),
            (T::Timetz(None), "01:02:03+01:02:03", 2438273088813351627),
            (T::Timestamp(None), "2000-01-01 00:00:00", -4403592609991167795),
            (T::Timestamp(None), "1970-01-01 00:00:00", -3440498327794531266),
            (T::Timestamp(None), "2026-12-03 10:11:12.131415", -9153079532046078505),
            (T::Timestamp(None), "infinity", 4938542303000433043),
            (T::Timestamp(None), "-infinity", -6050265599104649060),
            (T::Timestamp(None), "0044-03-15 00:00:00 BC", 1770148097111758017),
            (T::Timestamptz, "2000-01-01 00:00:00+00", -4403592609991167795),
            (T::Timestamptz, "2026-12-03 05:11:12.5+00", 4935098886858272163),
            (T::Timestamptz, "infinity", 4938542303000433043),
            (interval, "00:00:00", -4403592609991167795),
            (interval, "1 day", 1510475873825010920),
            (interval, "24:00:00", 1510475873825010920),
            (interval, "1 mon", -3825187674808932648),
            (interval, "30 days", -3825187674808932648),
            (interval, "-10 mons +3 days 04:05:06.789", 5763626971900409268),
            (interval, "infinity", 5746409742142248859),
            (interval, "-infinity", 6982671906058149066),
            (interval, "178000000 years", -2934422561232648050),
            (T::Char, "a", -7450143854264390420),
            (T::Char, "", -4403592609991167795),
            (T::Char, "\\377", -5017072347659237694),
            (T::Char, "\\200", 3045614218496662928),
            (T::Name, "a", -6705225459120232837),
            (T::Name, "warren snail line seven", -2246050820197199112),
            (T::Textual(Textual::Inet), "10.1.2.3", -6525495643535463377),
            (T::Textual(Textual::Inet), "10.1.2.3/8", -4436950161078454001),
            (T::Textual(Textual::Inet), "192.168.0.0/16", -6723074689218415806),
            (T::Textual(Textual::Inet), "::1", -1065249858457401445),
            (T::Textual(Textual::Inet), "2001:db8::ff00:42:8329/64", -7423952300268150575),
            (T::Textual(Textual::Inet), "0.0.0.0/0", -3830317238117325314),
            (T::Textual(Textual::Cidr), "10.0.0.0/8", 1378947278977587383),
            (T::Textual(Textual::Cidr), "2001:db8::/32", 1293225884648610890),
            (T::Macaddr, "08:00:2b:01:02:03", 1768134697032482061),
            (T::Macaddr, "ff:ff:ff:ff:ff:ff", -7704568024843280642),
            (T::Macaddr8, "08:00:2b:01:02:03:04:05", 7999712495155386569),
            (T::Xid, "7", 1708571371176205364),
            (T::Xid, "4294967295", -5017072347659237694),
            (T::Cid, "7", 1708571371176205364),
            (T::Xid8, "18446744073709551615", -5017072347659237694),
            (T::Xid8, "9223372036854775808", -6050265599104649060),
            (T::PgLsn, "16/B374D848", -2929327351578850412),
            (T::PgLsn, "FFFFFFFF/FFFFFFFF", -5017072347659237694),
            (T::Tid, "(0,0)", -7362609515257466920),
            (T::Tid, "(1,2)", 1885259739058554337),
            (T::Tid, "(70000,65535)", 1821183778346407759),
            (T::Tid, "(4294967295,1)", -102928536879743180),
            (T::Oid, "16384", -6848984053605178238),
            (built_in("oidvector").unwrap(), "", -5700645584453517373),
            (built_in("oidvector").unwrap(), "23", -2786435408416202157),
            (built_in("oidvector").unwrap(), "23 25 1043", 1520049243935695225),
            (built_in("int2vector").unwrap(), "1 2 3", 3794237549161324563),
            (T::Textual(Textual::Jsonb), "{}", 8816678312871386365),
            (T::Textual(Textual::Jsonb), "[]", 8816678312871386365),
            (T::Textual(Textual::Jsonb), "null", -406693721835905794),
            (T::Textual(Textual::Jsonb), "true", -3254377375350855979),
            (T::Textual(Textual::Jsonb), "false", 4819779429011091661),
            (T::Textual(Textual::Jsonb), "1.0", 5991816941579350622),
            (T::Textual(Textual::Jsonb), "\"a\"", 2518146575587059323),
            (T::Textual(Textual::Jsonb), "[1, \"a\", null, true]", -5435624224420113354),
            (
                T::Textual(Textual::Jsonb),
                "{\"b\": 1, \"aa\": [2, {\"c\": false}]}",
                5423205649692289093,
            ),
            (T::Textual(Textual::Jsonb), "{\"a\": {}}", -4399382448295926149),
            (T::Textual(Textual::Jsonb), "[[]]", 0),
            (T::Textual(Textual::Jsonb), "-2500", -4577369265751869034),
            (arr(T::Int4), "{}", 1),
            (arr(T::Int4), "{1}", 5968994663651403508),
            (arr(T::Int4), "{1,2,3}", 3794237549161324563),
            (arr(T::Int4), "{1,NULL,3}", -7260320992586660406),
            (arr(T::Int4), "{{1,2},{3,4}}", 2978102737670568589),
            (arr(T::Int4), "[0:1]={5,6}", 3324803466692924407),
            (arr(T::Text(None)), "{a,\"b c\",\"\"}", 7261752736193531517),
            (arr(T::Text(None)), "{NULL}", 31),
            (arr(num), "{1.0,2.50}", 3875043656475193556),
            (int4range, "empty", -6508754750701711957),
            (int4range, "[1,5)", 4507160956769842878),
            (int4range, "[1,6)", 1298667217312640948),
            (int4range, "(,5)", 1026635464883564127),
            (int4range, "[3,)", 7217348948526152122),
            (int4range, "(,)", 5321703002680977537),
            (built_in("numrange").unwrap(), "[1.5,2.5]", 7961359239538872822),
            (built_in("numrange").unwrap(), "(1,)", 3158233437892364343),
            (
                built_in("tsrange").unwrap(),
                "[\"2026-01-01 00:00:00\",\"2026-02-01 00:00:00\")",
                8482146923767875226,
            ),
            (built_in("daterange").unwrap(), "[2026-01-01,2026-02-02)", -3411396851016270639),
            (built_in("int4multirange").unwrap(), "{}", 1),
            (built_in("int4multirange").unwrap(), "{[1,3)}", 4860593578544510833),
            (built_in("int4multirange").unwrap(), "{[1,3),[5,9)}", -4208764377587236209),
            (built_in("int4multirange").unwrap(), "{(,0),[5,)}", 1488695212956040828),
            (record, "(1,a)", -6133831623022241210),
            (record, "(,a)", -6705225459120232837),
            (record, "(2,)", -7392185531961566647),
            (T::Textual(Textual::Aclitem), "=r/10", 7377740364220916745),
            (T::Textual(Textual::Aclitem), "10=arw*/10", 313429658193102331),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(ty, v, want)| match key(*ty, v, s) {
                Ok(h) if h as i64 == *want => None,
                got => Some(format!("{} {v}: {got:?}", ty.pg_name())),
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert_eq!(
            key(arr(T::Geometric(crate::geo::GeoKind::Point)), "{\"(1,2)\"}", s)
                .unwrap_err()
                .to_string(),
            "could not identify an extended hash function for type point"
        );
    }

    /// A row's partition over two keys, a NULL passed over, held to 18.6's
    /// satisfies_hash_partition.
    #[test]
    fn a_row_lies_where_postgresql_routes_it() {
        let rows: [(Option<&str>, Option<&str>, i32, i32); 8] = [
            (Some("-5"), Some("x"), 3, 2),
            (Some("-5"), Some("x"), 7, 6),
            (Some("1"), Some("a"), 3, 1),
            (Some("1"), Some("a"), 7, 0),
            (Some("2"), None, 3, 0),
            (Some("2"), None, 7, 6),
            (None, Some("zz"), 3, 1),
            (None, Some("zz"), 7, 5),
        ];
        for (k, t, m, r) in rows {
            let keys = [(T::Int4, k, None), (T::Text(None), t, None)];
            for x in 0..m {
                assert_eq!(satisfies(&keys, m, x).unwrap(), x == r, "{k:?} {t:?} {m} {x}");
            }
        }
        for b in ["t", "f"] {
            assert!(satisfies(&[(T::Boolean, Some(b), None)], 2, 0).unwrap(), "{b}");
        }
    }
}
