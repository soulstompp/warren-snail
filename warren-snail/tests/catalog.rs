//! The weather DDL read into tables, the table's orders and their indexes.

mod weather;

use warren_snail::catalog::{Catalog, ColumnType, Level};
use weather::DDL;

#[test]
fn the_weather_ddl_declares_its_orders_and_their_indexes() {
    let c = Catalog::parse(DDL).unwrap();
    let names: Vec<&str> = c.tables.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["weather.stations", "weather.readings"]);

    // With no CLUSTER ON, the primary key is the table's order; the index on the name is an order
    // of its own, ending in the table's order's key.
    let stations = c.table("weather.stations").unwrap();
    assert_eq!(stations.orders.len(), 2);
    assert_eq!(stations.orders[0].name, "stations_pkey");
    assert!(stations.orders[0].table_order && stations.orders[0].unique);
    assert_eq!(
        stations.orders[0].levels,
        [Level::Column(0), Level::Column(1)]
    );
    assert_eq!(stations.orders[0].columns, [0, 1, 2]);
    assert_eq!(stations.orders[1].name, "s_name");
    assert!(!stations.orders[1].table_order);
    assert_eq!(
        stations.orders[1].levels,
        [Level::Column(2), Level::Column(0), Level::Column(1)]
    );
    assert_eq!(stations.columns[2].ty, ColumnType::Text(Some(80)));

    // CLUSTER ON names the readings' order; the primary key and the month are orders of their own,
    // the month read through the schema's clock and carrying what INCLUDE names.
    let r = c.table("weather.readings").unwrap();
    let col = |n: &str| r.column(n).unwrap();
    let orders: Vec<&str> = r.orders.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(orders, ["r_station", "readings_pkey", "r_month"]);
    assert!(r.orders[0].table_order && !r.orders[0].unique);
    assert_eq!(
        r.orders[0].levels,
        [
            Level::Column(col("network_id")),
            Level::Column(col("station_no"))
        ]
    );
    assert_eq!(r.orders[0].columns, [0, 1, 2, 3, 4, 5]);
    assert!(!r.orders[1].table_order && r.orders[1].unique);
    assert_eq!(r.orders[1].levels, [Level::Column(col("reading_id"))]);
    assert_eq!(
        r.orders[1].columns,
        [col("reading_id"), col("network_id"), col("station_no")]
    );
    assert_eq!(
        r.orders[2].levels,
        [
            Level::MonthUtc(col("observed_at")),
            Level::Column(col("observed_at"))
        ]
    );
    assert_eq!(
        r.orders[2].columns,
        [
            col("observed_at"),
            col("checked_at"),
            col("network_id"),
            col("station_no")
        ]
    );
    assert_eq!(r.columns[col("feed")].ty, ColumnType::Text(Some(32)));
    assert_eq!(r.month_columns(), [col("observed_at")]);
    assert!(r.columns[col("observed_at")].not_null);
    assert!(!r.columns[col("checked_at")].not_null);
}

/// The facts `catalog --out` lists, as ddl.nu reads 18.6's catalog under an empty search path: an
/// expression as pg_get_expr writes it, a function of pg_catalog by its name alone and one of the
/// file's own by its schema; a materialized view's table no table (`ledgers/w29.md`, phase 35v,
/// W499).
#[test]
fn the_facts_write_an_expression_as_18_6_s_pg_get_expr_and_no_materialized_view_as_a_table() {
    let c = Catalog::parse(
        "CREATE SCHEMA s;
         CREATE FUNCTION s.twice(integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1 * 2';
         CREATE TABLE s.t (id integer PRIMARY KEY, a timestamptz DEFAULT now(), b text CHECK (lower(b) <> b),
             n integer DEFAULT s.twice(1), c timestamptz DEFAULT CURRENT_TIMESTAMP);
         CREATE INDEX t_lower ON s.t (lower(b));
         CREATE MATERIALIZED VIEW s.kept AS SELECT t.id FROM s.t t;",
    )
    .unwrap();
    let facts = c.facts();
    let fact = |object: &str, name: &str| {
        facts
            .iter()
            .find(|f| f.object == object && f.fact == name)
            .map(|f| f.value.as_str())
    };
    assert_eq!(fact("s.t.a", "default"), Some("now()"));
    assert_eq!(fact("s.t.n", "default"), Some("s.twice(1)"));
    assert_eq!(fact("s.t.c", "default"), Some("CURRENT_TIMESTAMP"));
    assert_eq!(fact("s.t.t_b_check", "check"), Some("lower(b) <> b"));
    assert_eq!(fact("s.t.t_lower", "keys"), Some("lower(b)"));
    assert_eq!(fact("s.t", "columns"), Some("5"));
    assert!(!facts.iter().any(|f| f.object.starts_with("s.kept")), "{facts:?}");
}
