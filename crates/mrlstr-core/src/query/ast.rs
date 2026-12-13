//! Strict JSON request vocabulary.
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use ulid::Ulid;

/// A boolean expression over Item values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Filter {
    /// Every child must match.
    And {
        /// Non-empty child expressions.
        and: Vec<Self>,
    },
    /// At least one child must match.
    Or {
        /// Non-empty child expressions.
        or: Vec<Self>,
    },
    /// Two-valued negation, including absent values.
    Not {
        /// The expression to negate.
        not: Box<Self>,
    },
    /// One typed comparison or presence test.
    Leaf(Leaf),
}

/// A comparison against one Field or reserved Item value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leaf {
    /// Field reference.
    pub field: String,
    /// Typed operator.
    pub op: Op,
    /// Operand, omitted for presence tests.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "operand"
    )]
    pub value: Option<Value>,
}

fn operand<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// Operators accepted by the Filter compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    /// Exact equality.
    Eq,
    /// Inequality of present values.
    Ne,
    /// Strictly less.
    Lt,
    /// Less or equal.
    Lte,
    /// Strictly greater.
    Gt,
    /// Greater or equal.
    Gte,
    /// Membership in an operand array.
    In,
    /// ASCII-insensitive substring.
    Contains,
    /// ASCII-insensitive prefix.
    StartsWith,
    /// Array contains one value.
    Has,
    /// Array contains any operand.
    HasAny,
    /// Array contains every distinct operand.
    HasAll,
    /// Present, non-empty for array Fields.
    IsSet,
    /// Negation of presence.
    IsEmpty,
}

impl Op {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Lt => "lt",
            Self::Lte => "lte",
            Self::Gt => "gt",
            Self::Gte => "gte",
            Self::In => "in",
            Self::Contains => "contains",
            Self::StartsWith => "starts_with",
            Self::Has => "has",
            Self::HasAny => "has_any",
            Self::HasAll => "has_all",
            Self::IsSet => "is_set",
            Self::IsEmpty => "is_empty",
        }
    }
}

/// Direction of a Sort or Group.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortDir {
    /// Increasing, absent last.
    #[default]
    Asc,
    /// Decreasing, absent last.
    Desc,
}

/// One requested ordering component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortKey {
    /// Sortable Field or reserved reference.
    pub field: String,
    /// Ordering direction.
    pub dir: SortDir,
}

/// The Field partitioning the filtered set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupBy {
    /// Groupable Field or reserved reference.
    pub field: String,
    /// Increasing by default.
    #[serde(default)]
    pub dir: SortDir,
}

/// Opaque sealed continuation, valid only for its request and process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(pub String);

/// One List query, shared with saved Views and Agent clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryRequest {
    /// Space-scoped List identity.
    #[serde(with = "crate::manifest::ulid_string")]
    pub list: Ulid,
    /// Absent or null selects all Items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Filter>,
    /// Up to three components, before forced manual order and identity.
    #[serde(default)]
    pub sort: Vec<SortKey>,
    /// Optional partition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<GroupBy>,
    /// Page size, defaults to 100, between 1 and 500.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Continue after the last examined Item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}
