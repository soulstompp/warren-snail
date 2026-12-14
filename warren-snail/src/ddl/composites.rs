//! ALTER TYPE's ADD, DROP, ALTER and RENAME ATTRIBUTE of a composite, read as 18.6's ALTER TABLE
//! reads them on the composite's relation: each column of the type, and of a type holding it,
//! taking its fields as they now stand, a dropped attribute's number kept; ALTER ATTRIBUTE … TYPE
//! refused in 18.6's words where a table's column uses the type.

use super::*;
use crate::deparse::depend::Addr;
use crate::oids::{full, Object as O};

impl Draft {
    /// The composite a name finds: its place among the types; refused in 18.6's words where it
    /// finds a relation of another kind or nothing.
    fn composite_at(&self, written: &str) -> Result<usize> {
        let key = self.type_key(written);
        let found = self
            .types
            .iter()
            .position(|t| t.name == key && matches!(t.kind, TypeKind::Composite { .. }));
        if let Some(at) = found {
            return Ok(at);
        }
        let f = full(&self.relation_key(written));
        if self.relation_kind(schema_of(&f), bare(&f)).is_some() {
            return Err(Error::coded(
                "42809",
                format!("\"{}\" is not a composite type", bare(written)),
            ));
        }
        Err(Error::coded("42P01", format!("relation \"{written}\" does not exist")))
    }

    /// ALTER TYPE's actions on a composite's attributes, and RENAME ATTRIBUTE.
    pub(super) fn composite_altered(&mut self, written: &str, change: AlterType) -> Result<Vec<String>> {
        let at = self.composite_at(written)?;
        let what = format!("ALTER TYPE {written}");
        let own = bare(&self.types[at].name).to_string();
        let was = self.declared_type(&self.types[at].clone(), &what)?;
        let mut notices = Vec::new();
        match change {
            AlterType::Attributes(actions) => {
                for a in actions {
                    match a {
                        Attribute::Add(name, ty, collation) => {
                            self.attribute_added(at, &own, name, ty, collation, was, &what)?
                        }
                        Attribute::Drop(name, if_exists, cascade) => {
                            let Some(place) = self.field_place(at, &name) else {
                                let missing =
                                    format!("column \"{name}\" of relation \"{own}\" does not exist");
                                if if_exists {
                                    notices.push(format!("{missing}, skipping"));
                                    continue;
                                }
                                return Err(Error::coded("42703", missing));
                            };
                            let rel = self.oids.of(&O::Class(full(&self.types[at].name))).unwrap_or(0);
                            let number = self.attribute_number(at, place);
                            let named = [Addr::column(rel, number.into())];
                            notices = self.dropping(&named, cascade, notices)?;
                        }
                        Attribute::Retype(name, ty, collation) => {
                            let Some(place) = self.field_place(at, &name) else {
                                return Err(Error::coded(
                                    "42703",
                                    format!("column \"{name}\" of relation \"{own}\" does not exist"),
                                ));
                            };
                            self.composite_unused(was, &own)?;
                            let held = self.held(&parse_type(&ty)?, &what)?;
                            if crate::composed::replace(held.0, was, ColumnType::Int2) != held.0 {
                                return Err(member_of_itself(&self.types[at].name));
                            }
                            own_rows(&format!("{written}.{name}"), &ty)?;
                            if let Some(k) = &collation {
                                self.collation_exists(k)?;
                            }
                            if let TypeKind::Composite { fields } = &mut self.types[at].kind {
                                fields[place] = (name, ty, collation);
                            }
                        }
                    }
                }
            }
            AlterType::RenameAttribute { from, to } => {
                let Some(place) = self.field_place(at, &from) else {
                    return Err(Error::coded("42703", format!("column \"{from}\" does not exist")));
                };
                if from != to && self.field_place(at, &to).is_some() {
                    return Err(Error::coded(
                        "42701",
                        format!("column \"{to}\" of relation \"{own}\" already exists"),
                    ));
                }
                // Each view and body in SQL's own words that reads it follows it, as 18.6's keep
                // the attribute by its number; a quoted body is read again at its next call.
                let schema = schema_of(&self.types[at].name).to_string();
                let printed = self.readers_printed(&schema, bare(&self.types[at].name), place, &to)?;
                if let TypeKind::Composite { fields } = &mut self.types[at].kind {
                    fields[place].0 = to;
                }
                self.readers_kept(printed)?;
            }
            _ => unreachable!("an enum's change"),
        }
        // Each column of the composite, or of a type holding it, takes its fields as they stand.
        if let Some(t) = self.types.get(at).cloned() {
            let now = self.declared_type(&t, &what)?;
            for t in &mut self.tables {
                for c in &mut t.columns {
                    c.ty = crate::composed::replace(c.ty, was, now);
                }
            }
        }
        Ok(notices)
    }

    /// ADD ATTRIBUTE: refused in 18.6's words where the composite holds the name, its type is
    /// none, or holds the composite.
    #[allow(clippy::too_many_arguments)]
    fn attribute_added(
        &mut self,
        at: usize,
        own: &str,
        name: String,
        ty: String,
        collation: Option<String>,
        was: ColumnType,
        what: &str,
    ) -> Result<()> {
        if self.field_place(at, &name).is_some() {
            return Err(Error::coded(
                "42701",
                format!("column \"{name}\" of relation \"{own}\" already exists"),
            ));
        }
        let held = self.held(&parse_type(&ty)?, what)?;
        if crate::composed::replace(held.0, was, ColumnType::Int2) != held.0 {
            return Err(member_of_itself(&self.types[at].name));
        }
        own_rows(&format!("{what}.{name}"), &ty)?;
        if let Some(k) = &collation {
            self.collation_exists(k)?;
        }
        if let TypeKind::Composite { fields } = &mut self.types[at].kind {
            fields.push((name, ty, collation));
        }
        Ok(())
    }

    /// The place of a composite's attribute among those it holds.
    fn field_place(&self, at: usize, name: &str) -> Option<usize> {
        match &self.types[at].kind {
            TypeKind::Composite { fields } => fields.iter().position(|f| f.0 == name),
            _ => None,
        }
    }

    /// The number pg_attribute gives the attribute at a place, past the dropped ones.
    pub(super) fn attribute_number(&self, at: usize, place: usize) -> i16 {
        crate::catalog::number_past(&self.types[at].dropped, place)
    }

    /// Refused in 18.6's words where a table's column, or a column of a type holding it, is of the
    /// composite: its rows hold its fields as they are typed.
    fn composite_unused(&self, was: ColumnType, own: &str) -> Result<()> {
        // A column of its array first, as 18.6 meets the array type's dependents before its own.
        let array = crate::composed::type_of(crate::composed::Composed::Array { element: was, domain: None });
        let uses = |t: ColumnType, of: ColumnType| crate::composed::replace(t, of, ColumnType::Int2) != t;
        let all = self.tables.iter().flat_map(|t| t.own_columns().iter().map(move |c| (t, c)));
        let (arrays, rest): (Vec<_>, Vec<_>) = all.partition(|(_, c)| uses(c.ty, array));
        if let Some((t, c)) = arrays.into_iter().chain(rest).find(|(_, c)| uses(c.ty, was)) {
            return Err(Error::coded(
                "0A000",
                format!("cannot alter type \"{own}\" because column \"{}.{}\" uses it", bare(&t.name), c.name),
            ));
        }
        Ok(())
    }

    /// A composite's attribute a DROP takes out: its place kept with what pg_attribute held there,
    /// the attributes past it numbered past it.
    pub(super) fn attribute_dropped(&mut self, catalog: &Catalog, name: &str, number: i32) {
        let Some(at) = self.types.iter().position(|t| full(&t.name) == name) else {
            return;
        };
        let rel = catalog.oids.of(&O::Class(name.to_string())).unwrap_or(0);
        let rows = crate::pgcatalog::file_rows(catalog, "pg_attribute");
        let row = rows.iter().find(|r| {
            r.get("attrelid").cloned().flatten() == Some(rel.to_string())
                && r.get("attnum").cloned().flatten() == Some(number.to_string())
        });
        let text = |k: &str| row.and_then(|r| r.get(k).cloned().flatten()).unwrap_or_default();
        let int = |k: &str| text(k).parse::<i64>().unwrap_or(0);
        let place = (0..)
            .find(|&p| self.attribute_number(at, p) as i32 == number)
            .unwrap_or(usize::MAX);
        let dropped = crate::catalog::Dropped::new(
            number as i16,
            int("attlen") as i16,
            text("attbyval") == "t",
            text("attalign").chars().next().unwrap_or('i'),
            text("attstorage").chars().next().unwrap_or('p'),
            "",
            int("attcollation") as u32,
            -1,
            0,
        );
        let t = &mut self.types[at];
        if let TypeKind::Composite { fields } = &mut t.kind {
            if place < fields.len() {
                fields.remove(place);
            }
        }
        t.dropped.push(dropped);
        t.dropped.sort_by_key(|d| d.number);
    }
}

/// 18.6's refusal of a composite holding itself.
fn member_of_itself(name: &str) -> Error {
    Error::coded(
        "42P16",
        format!("composite type {} cannot be made a member of itself", crate::oids::full(name)),
    )
}
