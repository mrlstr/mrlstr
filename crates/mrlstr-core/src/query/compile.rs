//! Snapshot schema validation and parameterized SQL compilation.
use super::{Filter, Leaf, Op, QueryRequest, SortDir};
use crate::{Error, Field, FieldType, document::normalize_created, index};
use rusqlite::{Connection, OptionalExtension, types::Value as SqlValue};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

pub(super) struct Schema {
    pub fields: Vec<Field>,
    pub completable: bool,
    held: BTreeMap<String, BTreeSet<String>>,
}

impl Schema {
    pub fn load(connection: &Connection, space: &str, list: &str) -> Result<Self, Error> {
        let completable = connection
            .query_row(
                "SELECT completable FROM lists WHERE space_id=?1 AND id=?2",
                [space, list],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let mut fields = Vec::new();
        for row in index::logical_query(
            connection,
            "SELECT key,name,type,options_json,sort,secret FROM fields WHERE space_id=?1 AND list_id=?2 ORDER BY key",
            [space, list],
        )? {
            let text = |name: &str| {
                row.get(name)
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Validation(format!("invalid indexed Field {name}")))
            };
            fields.push(Field {
                key: text("key")?.into(),
                name: text("name")?.into(),
                field_type: serde_json::from_value(Value::String(text("type")?.into()))?,
                options: row
                    .get("options_json")
                    .and_then(Value::as_str)
                    .map(serde_json::from_str)
                    .transpose()?,
                sort: row.get("sort").and_then(Value::as_str).map(str::to_owned),
                secret: row.get("secret").and_then(Value::as_i64) == Some(1),
            });
        }
        let mut held = BTreeMap::<String, BTreeSet<String>>::new();
        for field in &fields {
            let declared = choices(field)?;
            if field.field_type == FieldType::Select && declared.is_some() && !field.secret {
                let sql = "SELECT DISTINCT f.text_value AS value FROM item_fields f JOIN items i ON i.space_id=f.space_id AND i.id=f.item_id WHERE i.space_id=?1 AND i.list_id=?2 AND f.key=?3";
                let values = index::logical_query(connection, sql, [space, list, &field.key])?;
                held.insert(
                    field.key.clone(),
                    values
                        .into_iter()
                        .filter_map(|r| r.get("value").and_then(Value::as_str).map(str::to_owned))
                        .collect(),
                );
            }
        }
        Ok(Self {
            fields,
            completable,
            held,
        })
    }

    pub fn field(&self, name: &str, op: &str) -> Result<Reference<'_>, Error> {
        reference(&self.fields, self.completable, name).ok_or_else(|| invalid(name, op))
    }

    pub fn validate_leaf(&self, leaf: &Leaf) -> Result<Reference<'_>, Error> {
        let reference = self.field(&leaf.field, leaf.op.name())?;
        validate_leaf(leaf, reference)?;
        if let Some(field) = reference.field
            && let Some(choices) = choices(field)?
            && !matches!(leaf.op, Op::IsSet | Op::IsEmpty)
        {
            for value in operands(leaf) {
                let value = value
                    .as_str()
                    .ok_or_else(|| invalid(&leaf.field, leaf.op.name()))?;
                let tolerated = field.field_type == FieldType::Select
                    && matches!(leaf.op, Op::Eq | Op::In)
                    && self
                        .held
                        .get(&field.key)
                        .is_some_and(|held| held.contains(value));
                if !(choices.contains(&value) || tolerated) {
                    return Err(invalid(&leaf.field, leaf.op.name()));
                }
            }
        }
        Ok(reference)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Reference<'a> {
    pub kind: FieldType,
    pub secret: bool,
    pub field: Option<&'a Field>,
    pub created: bool,
    pub parent: bool,
}

pub(super) fn reference<'a>(
    fields: &'a [Field],
    completable: bool,
    name: &str,
) -> Option<Reference<'a>> {
    let kind = match name {
        "title" | "sort" | "parent" => FieldType::Text,
        "done" if completable => FieldType::Checkbox,
        "created" => FieldType::Date,
        _ => {
            let field = fields.iter().find(|f| f.key == name)?;
            return Some(Reference {
                kind: field.field_type,
                secret: field.secret,
                field: Some(field),
                created: false,
                parent: false,
            });
        }
    };
    Some(Reference {
        kind,
        secret: false,
        field: None,
        created: name == "created",
        parent: name == "parent",
    })
}

pub(super) fn invalid(field: &str, op: &str) -> Error {
    Error::Validation(format!("invalid Field {field} operator {op}"))
}

pub(super) fn choices(field: &Field) -> Result<Option<Vec<&str>>, Error> {
    if !matches!(field.field_type, FieldType::Select | FieldType::Multiselect) {
        return Ok(None);
    }
    let Some(value) = field.options.as_ref().and_then(|o| o.get("choices")) else {
        return Ok(None);
    };
    let values = value
        .as_array()
        .ok_or_else(|| invalid(&field.key, "choices"))?;
    let strings: Vec<_> = values.iter().filter_map(toml::Value::as_str).collect();
    if !(1..=256).contains(&values.len())
        || strings.len() != values.len()
        || strings.iter().any(|s| s.is_empty())
        || strings.iter().copied().collect::<BTreeSet<_>>().len() != strings.len()
    {
        return Err(invalid(&field.key, "choices"));
    }
    Ok(Some(strings))
}

pub(super) fn operands(leaf: &Leaf) -> Vec<&Value> {
    match leaf.value.as_ref() {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v) => vec![v],
        None => vec![],
    }
}

pub(super) fn validate_leaf(leaf: &Leaf, r: Reference<'_>) -> Result<(), Error> {
    let fail = || invalid(&leaf.field, leaf.op.name());
    if leaf.field == "sort" {
        return Err(fail());
    }
    if matches!(leaf.op, Op::IsSet | Op::IsEmpty) {
        return if leaf.value.is_none() {
            Ok(())
        } else {
            Err(fail())
        };
    }
    if r.secret {
        return Err(fail());
    }
    let allowed = if r.parent {
        matches!(leaf.op, Op::Eq | Op::Ne | Op::In)
    } else {
        match r.kind {
            FieldType::Text | FieldType::Url => matches!(
                leaf.op,
                Op::Eq | Op::Ne | Op::In | Op::Contains | Op::StartsWith
            ),
            FieldType::Select => matches!(leaf.op, Op::Eq | Op::Ne | Op::In),
            FieldType::Number | FieldType::Rating | FieldType::Date => matches!(
                leaf.op,
                Op::Eq | Op::Ne | Op::In | Op::Lt | Op::Lte | Op::Gt | Op::Gte
            ),
            FieldType::Checkbox => leaf.op == Op::Eq,
            FieldType::Multiselect | FieldType::Relation => {
                matches!(leaf.op, Op::Has | Op::HasAny | Op::HasAll)
            }
        }
    };
    if !allowed {
        return Err(fail());
    }
    let value = leaf.value.as_ref().ok_or_else(fail)?;
    let array = matches!(leaf.op, Op::In | Op::HasAny | Op::HasAll);
    if array != value.is_array()
        || (array
            && !value
                .as_array()
                .is_some_and(|a| (1..=64).contains(&a.len())))
    {
        return Err(fail());
    }
    for v in operands(leaf) {
        let valid = if r.parent || r.kind == FieldType::Relation {
            v.as_str()
                .is_some_and(|s| s.parse::<ulid::Ulid>().is_ok_and(|id| id.to_string() == s))
        } else {
            match r.kind {
                FieldType::Number | FieldType::Rating => v.as_f64().is_some_and(f64::is_finite),
                FieldType::Checkbox => v.is_boolean(),
                FieldType::Date if r.created => {
                    v.as_str().is_some_and(|s| normalize_created(s).is_ok())
                }
                FieldType::Date => v
                    .as_str()
                    .is_some_and(|s| s.len() == 10 && s.parse::<jiff::civil::Date>().is_ok()),
                _ => v.is_string(),
            }
        };
        if !valid {
            return Err(fail());
        }
    }
    Ok(())
}

pub(super) fn validate_shape(
    filter: &Filter,
    depth: usize,
    leaves: &mut usize,
) -> Result<(), Error> {
    if depth > 8 {
        return Err(Error::Validation("filter depth exceeds 8".into()));
    }
    match filter {
        Filter::Leaf(_) => {
            *leaves += 1;
            if *leaves > 64 {
                return Err(Error::Validation("filter exceeds 64 leaves".into()));
            }
        }
        Filter::And { and: children } | Filter::Or { or: children } => {
            if children.is_empty() || children.len() > 64 {
                return Err(Error::Validation(
                    "filter children must contain 1 to 64 nodes".into(),
                ));
            }
            for child in children {
                validate_shape(child, depth + 1, leaves)?;
            }
        }
        Filter::Not { not } => validate_shape(not, depth + 1, leaves)?,
    }
    Ok(())
}

pub(super) struct Order {
    pub expr: String,
    pub dir: SortDir,
    pub text: bool,
}

pub(super) struct Compiled {
    pub from: String,
    pub filter: String,
    pub params: Vec<SqlValue>,
    pub order: Vec<Order>,
    pub group: Option<String>,
}

struct Compiler<'a> {
    schema: &'a Schema,
    params: Vec<SqlValue>,
    joins: BTreeMap<String, usize>,
}

impl Compiler<'_> {
    fn param(&mut self, value: SqlValue) -> String {
        self.params.push(value);
        format!("?{}", self.params.len())
    }

    fn column(&mut self, name: &str, r: Reference<'_>) -> String {
        if r.field.is_none() {
            return match name {
                "created" => "items.created_instant".into(),
                "parent" => "json_extract(items.fields_json,'$.parent')".into(),
                "title" => "items.title".into(),
                "done" => "items.done".into(),
                _ => "items.sort".into(),
            };
        }
        let n = if let Some(n) = self.joins.get(name) {
            *n
        } else {
            let n = self.joins.len();
            self.joins.insert(name.into(), n);
            n
        };
        let column = if r.secret {
            "bool_value"
        } else {
            match r.kind {
                FieldType::Number | FieldType::Rating => "num_value",
                FieldType::Date => "date_value",
                FieldType::Checkbox => "bool_value",
                _ => "text_value",
            }
        };
        format!("f{n}.{column}")
    }

    fn filter(&mut self, filter: &Filter) -> Result<String, Error> {
        match filter {
            Filter::And { and: children } | Filter::Or { or: children } => {
                let join = if matches!(filter, Filter::And { .. }) {
                    " AND "
                } else {
                    " OR "
                };
                Ok(format!(
                    "({})",
                    children
                        .iter()
                        .map(|f| self.filter(f))
                        .collect::<Result<Vec<_>, _>>()?
                        .join(join)
                ))
            }
            Filter::Not { not } => Ok(format!("NOT (coalesce({},0))", self.filter(not)?)),
            Filter::Leaf(leaf) => {
                let r = self.schema.validate_leaf(leaf)?;
                let col = self.column(&leaf.field, r);
                let set = if r.secret {
                    format!("{col}=1")
                } else if matches!(r.kind, FieldType::Multiselect | FieldType::Relation) {
                    format!("{col} IS NOT NULL AND json_array_length({col})>0")
                } else {
                    format!("{col} IS NOT NULL")
                };
                if leaf.op == Op::IsSet {
                    return Ok(format!("coalesce(({set}),0)"));
                }
                if leaf.op == Op::IsEmpty {
                    return Ok(format!("NOT coalesce(({set}),0)"));
                }
                let mut values = operands(leaf)
                    .into_iter()
                    .map(|v| {
                        if r.created {
                            Ok(SqlValue::Text(normalize_created(
                                v.as_str()
                                    .ok_or_else(|| invalid(&leaf.field, leaf.op.name()))?,
                            )?))
                        } else {
                            sql_value(v)
                        }
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                if leaf.op == Op::HasAll {
                    let mut unique = Vec::new();
                    for value in values {
                        if !unique.contains(&value) {
                            unique.push(value);
                        }
                    }
                    values = unique;
                }
                if matches!(leaf.op, Op::Contains | Op::StartsWith)
                    && let Some(SqlValue::Text(s)) = values.first_mut()
                {
                    *s = s
                        .replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_");
                    *s = if leaf.op == Op::Contains {
                        format!("%{s}%")
                    } else {
                        format!("{s}%")
                    };
                }
                let n = values.len();
                let params = values
                    .into_iter()
                    .map(|v| self.param(v))
                    .collect::<Vec<_>>();
                let p = params.first().map_or("NULL", String::as_str);
                let expr = match leaf.op {
                    Op::Eq => format!("{col}={p}"),
                    Op::Ne => format!("{col} IS NOT NULL AND {col}<>{p}"),
                    Op::Lt => format!("{col}<{p}"),
                    Op::Lte => format!("{col}<={p}"),
                    Op::Gt => format!("{col}>{p}"),
                    Op::Gte => format!("{col}>={p}"),
                    Op::In => format!("{col} IN ({})", params.join(",")),
                    Op::Contains | Op::StartsWith => format!("{col} LIKE {p} ESCAPE '\\'"),
                    Op::Has | Op::HasAny => format!(
                        "EXISTS (SELECT 1 FROM json_each({col}) WHERE value IN ({}))",
                        params.join(",")
                    ),
                    Op::HasAll => format!(
                        "(SELECT count(DISTINCT value) FROM json_each({col}) WHERE value IN ({}))={n}",
                        params.join(",")
                    ),
                    Op::IsSet | Op::IsEmpty => unreachable!(),
                };
                Ok(format!("coalesce(({expr}),0)"))
            }
        }
    }

    fn ordering(&mut self, name: &str, dir: SortDir, group: bool) -> Result<Vec<Order>, Error> {
        let op = if group { "group_by" } else { "sort" };
        let r = self.schema.field(name, op)?;
        let allowed = !r.secret
            && if group {
                r.parent
                    || r.created
                    || matches!(
                        r.kind,
                        FieldType::Select | FieldType::Checkbox | FieldType::Date
                    )
            } else {
                !r.parent && !matches!(r.kind, FieldType::Multiselect | FieldType::Relation)
            };
        if !allowed {
            return Err(invalid(name, op));
        }
        let mut col = self.column(name, r);
        if group && r.created {
            col = format!("substr({col},1,10)");
        }
        let mut order = Vec::new();
        if let Some(field) = r.field
            && r.kind == FieldType::Select
            && let Some(choices) = choices(field)?
        {
            let mut arms = Vec::new();
            for (i, choice) in choices.iter().enumerate() {
                let p = self.param(SqlValue::Text((*choice).into()));
                arms.push(format!("WHEN {p} THEN {i}"));
            }
            order.push(Order {
                expr: format!(
                    "CASE WHEN {col} IS NULL THEN NULL ELSE CASE {col} {} ELSE {} END END",
                    arms.join(" "),
                    choices.len()
                ),
                dir,
                text: false,
            });
        }
        let text = name != "sort"
            && matches!(r.kind, FieldType::Text | FieldType::Url | FieldType::Select);
        order.push(Order {
            expr: if text {
                format!("mrlstr_prefix({col},256)")
            } else {
                col
            },
            dir,
            text,
        });
        Ok(order)
    }
}

pub(super) fn sql_value(value: &Value) -> Result<SqlValue, Error> {
    Ok(match value {
        Value::Null => SqlValue::Null,
        Value::String(s) => SqlValue::Text(s.clone()),
        Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
        Value::Number(n) => SqlValue::Real(
            n.as_f64()
                .ok_or_else(|| Error::Validation("invalid numeric operand".into()))?,
        ),
        _ => return Err(Error::Validation("invalid scalar operand".into())),
    })
}

impl Compiled {
    pub fn new(schema: &Schema, request: &QueryRequest, space: &str) -> Result<Self, Error> {
        if !(1..=500).contains(&request.limit.unwrap_or(100)) {
            return Err(Error::Validation("limit must be 1 to 500".into()));
        }
        if request.sort.len() > 3 {
            return Err(Error::Validation("sort exceeds three Fields".into()));
        }
        if let Some(f) = &request.filter {
            validate_shape(f, 1, &mut 0)?;
        }
        let mut compiler = Compiler {
            schema,
            params: vec![
                SqlValue::Text(space.into()),
                SqlValue::Text(request.list.to_string()),
            ],
            joins: BTreeMap::new(),
        };
        let filter = request
            .filter
            .as_ref()
            .map(|f| compiler.filter(f))
            .transpose()?
            .unwrap_or_else(|| "1".into());
        let mut order = Vec::new();
        let group = if let Some(group) = &request.group_by {
            // Group identities and counts retain full values even when ordering
            // their text components uses bounded prefixes.
            let r = schema.field(&group.field, "group_by")?;
            let mut expr = compiler.column(&group.field, r);
            if r.created {
                expr = format!("substr({expr},1,10)");
            }
            let group_order = compiler.ordering(&group.field, group.dir, true)?;
            order.extend(group_order);
            Some(expr)
        } else {
            None
        };
        for sort in &request.sort {
            order.extend(compiler.ordering(&sort.field, sort.dir, false)?);
        }
        order.push(Order {
            expr: "items.sort".into(),
            dir: SortDir::Asc,
            text: false,
        });
        order.push(Order {
            expr: "items.id".into(),
            dir: SortDir::Asc,
            text: false,
        });
        let mut from = "items".to_owned();
        for (name, n) in compiler.joins.clone() {
            let p = compiler.param(SqlValue::Text(name));
            write!(from, " LEFT JOIN item_fields f{n} ON f{n}.space_id=items.space_id AND f{n}.item_id=items.id AND f{n}.key={p}")
                .map_err(|_| Error::Validation("could not construct query".into()))?;
        }
        Ok(Self {
            from,
            filter: format!("items.space_id=?1 AND items.list_id=?2 AND ({filter})"),
            params: compiler.params,
            order,
            group,
        })
    }

    pub fn order_sql(&self) -> String {
        self.order
            .iter()
            .map(|o| {
                format!(
                    "({0} IS NULL) ASC,{0}{1} {2}",
                    o.expr,
                    if o.text { " COLLATE NOCASE" } else { "" },
                    if o.dir == SortDir::Asc { "ASC" } else { "DESC" }
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn after(&self, values: &[Value], params: &mut Vec<SqlValue>) -> Result<String, Error> {
        if values.len() != self.order.len() {
            return Err(super::cursor::invalid());
        }
        let mut prefix = Vec::new();
        let mut alternatives = Vec::new();
        for (o, value) in self.order.iter().zip(values) {
            params.push(sql_value(value)?);
            let p = format!("?{}", params.len());
            let collation = if o.text { " COLLATE NOCASE" } else { "" };
            let col = format!("({}){collation}", o.expr);
            let flag = i32::from(value.is_null());
            let flag_expr = format!("({} IS NULL)", o.expr);
            alternatives.push(format!(
                "({}{} {flag_expr}>{flag})",
                prefix.join(" AND "),
                if prefix.is_empty() { "" } else { " AND" }
            ));
            if !value.is_null() {
                let direction = if o.dir == SortDir::Asc { ">" } else { "<" };
                let mut terms = prefix.clone();
                terms.push(format!("{flag_expr}=0 AND {col}{direction}{p}{collation}"));
                alternatives.push(format!("({})", terms.join(" AND ")));
            }
            prefix.push(format!("{flag_expr}={flag} AND {col} IS {p}{collation}"));
        }
        Ok(format!("({})", alternatives.join(" OR ")))
    }

    pub fn values(&self, connection: &Connection, id: &str) -> Result<Option<Vec<Value>>, Error> {
        let mut params = self.params.clone();
        params.push(SqlValue::Text(id.into()));
        let columns = self
            .order
            .iter()
            .enumerate()
            .map(|(i, o)| format!("{} AS v{i}", o.expr))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT {columns} FROM {} WHERE items.space_id=?1 AND items.list_id=?2 AND items.id=?{}",
            self.from,
            params.len()
        );
        let rows = index::logical_query(connection, &sql, rusqlite::params_from_iter(params))?;
        Ok(rows.first().map(|row| {
            (0..self.order.len())
                .map(|i| row.get(&format!("v{i}")).cloned().unwrap_or(Value::Null))
                .collect()
        }))
    }
}
