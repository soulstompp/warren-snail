//! A snail of format 7 or 8, as warren-snail 0.1.0 or 0.1.1 made it, is refused by name as it is
//! opened, to read or to write, by the library and by the command, with the way across: `out` it
//! with 0.1.x and `write` it afresh with this build. Each file in `tests/formats` was made by the
//! version published on crates.io: `write` of `DDL` with no rows, then `exec` of
//! `INSERT INTO t VALUES (1, 'one'), (2, 'two')`, into `seven.snail` by 0.1.0 and `eight.snail` by
//! 0.1.1; and `out.parquet`, the table each version put `out` of its own snail, the two byte for
//! byte the same.

mod weather;

use std::path::{Path, PathBuf};
use std::process::Command;
use warren_snail::read::Snail;
use weather::tmp;

#[cfg(feature = "standalone")]
const DDL: &str = "CREATE TABLE t (id bigint PRIMARY KEY, name text);";

/// The way across, after the format a file names.
const WAY: &str = "made by 0.1.x: `out` it with 0.1.x and `write` it afresh with 0.2.0";

/// The old snails: the file, the version that made it and the format it names.
const MADE: [(&str, &str, u32); 2] = [("seven.snail", "0.1.0", 7), ("eight.snail", "0.1.1", 8)];

fn made(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/formats")
        .join(name)
}

/// A copy of a file `made` names, where a test may write: each test's at a path of its own, `by`.
fn copied(name: &str, by: &str) -> PathBuf {
    let path = tmp(&format!("formats-{by}-{name}"));
    std::fs::copy(made(name), &path).unwrap();
    path
}

#[test]
fn a_snail_0_1_x_made_is_refused_by_name_as_it_is_opened_and_left_as_it_was() {
    for (name, version, format) in MADE {
        let path = copied(name, "opened");
        let before = std::fs::read(&path).unwrap();
        assert_eq!(before[8..12], format.to_le_bytes(), "{version}");
        let says = format!("the snail is of format {format}, {WAY}");
        assert_eq!(
            Snail::open(&path).err().unwrap().to_string(),
            says,
            "{version}"
        );
        assert_eq!(
            warren_snail::file::Reader::open(&path)
                .unwrap()
                .root()
                .unwrap_err()
                .to_string(),
            says,
            "{version}"
        );
        assert_eq!(
            warren_snail::file::Writer::open(&path)
                .err()
                .unwrap()
                .to_string(),
            says,
            "{version}"
        );
        #[cfg(feature = "standalone")]
        assert_eq!(
            Snail::open_writing(&path).err().unwrap().to_string(),
            says,
            "{version}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{version}");
    }
}

#[test]
fn the_command_refuses_a_snail_0_1_x_made_by_name() {
    for (name, version, format) in MADE {
        let path = copied(name, "command");
        let dir = tmp(&format!("formats-{version}-out"));
        let says = format!("the snail is of format {format}, {WAY}\n");
        for args in [
            vec!["census", path.to_str().unwrap()],
            vec![
                "out",
                path.to_str().unwrap(),
                "--dir",
                dir.to_str().unwrap(),
            ],
        ] {
            let run = Command::new(env!("CARGO_BIN_EXE_warren-snail"))
                .args(&args)
                .output()
                .unwrap();
            assert!(!run.status.success(), "{version} {args:?}");
            assert_eq!(
                String::from_utf8_lossy(&run.stderr),
                says,
                "{version} {args:?}"
            );
        }
    }
}

#[test]
#[cfg(feature = "standalone")]
fn what_0_1_x_puts_out_is_written_afresh_its_rows_whole() {
    use weather::{fresh, ints64, texts};
    let path = tmp("formats-afresh.snail");
    warren_snail::write::write_parquet(
        &path,
        &warren_snail::catalog::Catalog::parse(DDL).unwrap(),
        &[("t".into(), made("out.parquet"))],
        weather::span(),
        None,
        None,
    )
    .unwrap();
    // Its root, of generation 1, lies in the second copy, and names format 9.
    assert_eq!(
        std::fs::read(&path).unwrap()[4096 + 8..4096 + 12],
        9u32.to_le_bytes()
    );
    let (b, _) = fresh(&path)
        .ask("SELECT id, name FROM t ORDER BY id", None)
        .unwrap();
    assert_eq!(ints64(b.column(0).as_ref()), [Some(1), Some(2)]);
    assert_eq!(
        texts(b.column(1).as_ref()),
        [Some("one".to_string()), Some("two".to_string())]
    );
}

/// `s` of the rows of `nine-listed.snail` in the order of `id`, as 18.6 answered on the same
/// statements, before and after `UPDATE f.t SET w = w + 1 WHERE id % 3 = 0`.
#[cfg(feature = "standalone")]
const LISTED: &str = "x1,x2,x3,x4,x5,x6,x7,x8,x9,x10,x11,x12,x13,x14,x15,x16,x17,x18,x19,x20,\
    x21,x22,x23,x24,x25,x26,x27,x28,x29,x30,r31,r32,r33,r34,r35,r36,r37,r38,r39,r46,r47,r48,r49,\
    r56,r57,r58,r59,r60,r61,r62,r63,r64,r65,r66,r67,r68,r69,r70,r71,r72,r73,r74,r75,r76,r77,r78,\
    r79,r80,r81,r82,r83,r84,r85,r86,r87,r88,r89,r90,r91,r92,r93,r94,r95,r96,r97,r98,r99,r100,r40,\
    r41,r42,r43,r44,r45";

#[test]
#[cfg(feature = "standalone")]
fn a_snail_an_earlier_0_2_0_build_wrote_its_maps_listing_every_dead_row_is_read_and_written() {
    // `nine-listed.snail` was written by this crate at 2c2c045, before a page map kept its dead
    // rows as runs: `write` of `CREATE SCHEMA f; CREATE TABLE f.t (id integer PRIMARY KEY, w integer
    // NOT NULL, s text); CREATE INDEX t_w ON f.t (w);`, then `exec` of the INSERT of 100 rows
    // (`id`, `id * 10`, `'r' || id`), `s` set to `'x' || id` where `id <= 30`, `w + 1000` where
    // `id > 90`, `id + 1000` where `id` is 40 to 45, and the rows 50 to 55 deleted.
    use weather::{ints64, texts};
    let path = copied("nine-listed.snail", "listed");
    let q = "SELECT count(*), sum(id), sum(w), string_agg(s, ',' ORDER BY id) FROM f.t";
    let answer = |w: &mut Snail, sum_w: i64| {
        let (b, _) = w.ask(q, None).unwrap();
        assert_eq!(
            (0..3).map(|c| ints64(b.column(c).as_ref())[0]).collect::<Vec<_>>(),
            [Some(94), Some(10_735), Some(sum_w)]
        );
        assert_eq!(texts(b.column(3).as_ref()), [Some(LISTED.to_string())]);
    };
    let mut w = Snail::open_writing(&path).unwrap();
    // Its chains as it wrote them: 30 + 10 rows updated in place on the order, 6 moved; on `t_w`, the
    // 10 rows whose `w` moved and the 6 whose key did.
    let chains: Vec<(String, u64, u64)> = w
        .blocks()
        .unwrap()
        .into_iter()
        .filter(|b| b.column == "id")
        .map(|b| (b.order, b.dead, b.chains))
        .collect();
    assert_eq!(chains, [("t_pkey".into(), 52, 46), ("t_w".into(), 22, 16)]);
    answer(&mut w, 57_350);
    let (b, _) = w
        .ask("SELECT count(*), sum(id), sum(w) FROM f.t WHERE w > 500", None)
        .unwrap();
    assert_eq!(
        (0..3).map(|c| ints64(b.column(c).as_ref())[0]).collect::<Vec<_>>(),
        [Some(45), Some(3_510), Some(45_100)]
    );
    assert_eq!(
        w.execute("UPDATE f.t SET w = w + 1 WHERE id % 3 = 0").unwrap().rows,
        31
    );
    answer(&mut w, 57_381);
    Snail::open(&path).unwrap().census().unwrap();
    let mut again = Snail::open(&path).unwrap();
    answer(&mut again, 57_381);
}
