//! Copies of arrays, tuples and derived structs.
//!
//! The compiler describes the static type being cloned with a [`CloneShape`].
//! A native copies every container the shape names, with one memo and one depth
//! budget for the whole value, and releases each source borrow before it
//! returns. Values copied by a `Clone` implementation stay in place and are
//! listed in a work list; generated code then calls the implementation for each
//! listed position in order and stores its result there. A user implementation
//! therefore runs only after the traversal succeeded, never observes the copy,
//! and cannot be reached through a held borrow.
use crate::error::RuntimeError;
use crate::heap::HeapRef;
use crate::value::{ArrayValue, RecordValue, Value};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

/// Containers nested inside each other in one copied value.
const MAX_CLONE_DEPTH: usize = 64;
/// Nesting of a decoded shape. The checker bounds the types it is built from.
const MAX_SHAPE_DEPTH: usize = 512;

/// How the parts of a value of one static type are copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CloneShape {
    /// A value the copy shares: a primitive, a string, nil or an Error.
    Scalar,
    Array(Box<Self>),
    Tuple(Vec<Self>),
    /// nil stays nil. Other values follow the inner shape.
    Nullable(Box<Self>),
    /// A value copied by the `Clone` implementation with this index.
    Leaf(usize),
    /// A struct deriving `Clone`: each field is copied by its shape.
    Fields(Vec<(String, Self)>),
}

impl CloneShape {
    /// Whether copying calls a `Clone` implementation or rebuilds a struct,
    /// which the structural clone alone cannot do.
    pub(crate) fn is_composed(&self) -> bool {
        match self {
            Self::Scalar => false,
            Self::Array(inner) | Self::Nullable(inner) => inner.is_composed(),
            Self::Tuple(items) => items.iter().any(Self::is_composed),
            Self::Leaf(_) | Self::Fields(_) => true,
        }
    }

    /// The form passed to the native as a constant string.
    pub(crate) fn encode(&self) -> String {
        let mut text = String::new();
        self.write(&mut text);
        text
    }

    fn write(&self, text: &mut String) {
        match self {
            Self::Scalar => text.push('s'),
            Self::Array(inner) => {
                text.push('a');
                inner.write(text);
            }
            Self::Nullable(inner) => {
                text.push('n');
                inner.write(text);
            }
            Self::Tuple(items) => {
                text.push_str("t(");
                for item in items {
                    item.write(text);
                }
                text.push(')');
            }
            Self::Leaf(index) => {
                // Writing to a string cannot fail.
                let _ = write!(text, "l{index};");
            }
            Self::Fields(fields) => {
                text.push_str("f(");
                for (name, shape) in fields {
                    let _ = write!(text, "{}:{name}", name.len());
                    shape.write(text);
                }
                text.push(')');
            }
        }
    }

    /// Rejects text that no compiler produced instead of trusting an artifact.
    fn decode(text: &str) -> Option<Self> {
        let mut rest = text;
        let shape = Self::read(&mut rest, 0)?;
        rest.is_empty().then_some(shape)
    }

    fn read(rest: &mut &str, depth: usize) -> Option<Self> {
        if depth >= MAX_SHAPE_DEPTH {
            return None;
        }
        let tag = take_char(rest)?;
        Some(match tag {
            's' => Self::Scalar,
            'a' => Self::Array(Box::new(Self::read(rest, depth + 1)?)),
            'n' => Self::Nullable(Box::new(Self::read(rest, depth + 1)?)),
            't' => {
                *rest = rest.strip_prefix('(')?;
                let mut items = Vec::new();
                while !rest.starts_with(')') {
                    let item = Self::read(rest, depth + 1)?;
                    items.try_reserve(1).ok()?;
                    items.push(item);
                }
                *rest = &rest[1..];
                Self::Tuple(items)
            }
            'l' => Self::Leaf(take_number(rest, ';')?),
            'f' => {
                *rest = rest.strip_prefix('(')?;
                let mut fields = Vec::new();
                while !rest.starts_with(')') {
                    let length = take_number(rest, ':')?;
                    let name = rest.get(..length)?.to_owned();
                    *rest = &rest[length..];
                    let shape = Self::read(rest, depth + 1)?;
                    fields.try_reserve(1).ok()?;
                    fields.push((name, shape));
                }
                *rest = &rest[1..];
                Self::Fields(fields)
            }
            _ => return None,
        })
    }
}

fn take_char(rest: &mut &str) -> Option<char> {
    let mut characters = rest.chars();
    let character = characters.next()?;
    *rest = characters.as_str();
    Some(character)
}

fn take_number(rest: &mut &str, end: char) -> Option<usize> {
    let (digits, after) = rest.split_once(end)?;
    let number = digits.parse().ok()?;
    *rest = after;
    Some(number)
}

fn exhausted() -> RuntimeError {
    RuntimeError::ResourceLimit { resource: "clone" }
}

fn mismatch() -> RuntimeError {
    RuntimeError::TypeMismatch { op: "clone" }
}

fn borrowed() -> RuntimeError {
    RuntimeError::InvalidArgument { op: "clone" }
}

/// A position of the copy that a `Clone` implementation fills.
struct Pending {
    /// Set once the container holding the position has been built.
    container: Value,
    key: Value,
    implementation: usize,
}

/// Where a value sits in the container being copied.
#[derive(Clone, Copy)]
enum Position<'a> {
    Index(usize),
    Field(&'a str),
}

impl Position<'_> {
    fn key(self) -> Value {
        match self {
            Self::Index(index) => Value::Int(index as i64),
            Self::Field(name) => Value::Str(name.into()),
        }
    }
}

#[derive(Default)]
struct Traversal {
    /// Containers on the current path, which a cycle would reach again.
    active: HashSet<usize>,
    /// Finished copies, so that a shared container is copied once.
    copies: HashMap<usize, Value>,
    work: Vec<Pending>,
}

impl Traversal {
    /// Copies one value. The caller owns the position: it receives the index of
    /// the pending entry when a `Clone` implementation must replace the value.
    fn copy(
        &mut self,
        value: &Value,
        shape: &CloneShape,
        position: Position<'_>,
        depth: usize,
    ) -> Result<(Value, Option<usize>), RuntimeError> {
        if matches!(value, Value::Error(_)) {
            return Ok((value.clone(), None));
        }
        match shape {
            CloneShape::Scalar if is_scalar(value) => Ok((value.clone(), None)),
            CloneShape::Scalar => Err(mismatch()),
            CloneShape::Nullable(_) if matches!(value, Value::Nil) => Ok((Value::Nil, None)),
            CloneShape::Nullable(inner) => self.copy(value, inner, position, depth),
            CloneShape::Leaf(implementation) => {
                self.work.try_reserve(1).map_err(|_| exhausted())?;
                self.work.push(Pending {
                    container: Value::Nil,
                    key: position.key(),
                    implementation: *implementation,
                });
                Ok((value.clone(), Some(self.work.len() - 1)))
            }
            CloneShape::Array(element) => self.container(value, depth, |_| Some(element)),
            CloneShape::Tuple(items) => self.container(value, depth, |index| items.get(index)),
            CloneShape::Fields(fields) => self.record(value, fields, depth),
        }
    }

    fn container<'s>(
        &mut self,
        value: &Value,
        depth: usize,
        shape: impl Fn(usize) -> Option<&'s CloneShape>,
    ) -> Result<(Value, Option<usize>), RuntimeError> {
        let Value::Array(array) = value else {
            return Err(mismatch());
        };
        let identity = array.identity();
        if let Some(copy) = self.copies.get(&identity) {
            return Ok((copy.clone(), None));
        }
        self.active.try_reserve(1).map_err(|_| exhausted())?;
        if depth >= MAX_CLONE_DEPTH || !self.active.insert(identity) {
            return Err(exhausted());
        }
        let source = array.try_borrow().map_err(|_| borrowed())?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(source.len())
            .map_err(|_| exhausted())?;
        let mut direct = Vec::new();
        for (index, item) in source.iter().enumerate() {
            let shape = shape(index).ok_or_else(mismatch)?;
            let (copy, pending) = self.copy(item, shape, Position::Index(index), depth + 1)?;
            if let Some(pending) = pending {
                direct.try_reserve(1).map_err(|_| exhausted())?;
                direct.push(pending);
            }
            values.push(copy);
        }
        drop(source);
        let copy = Value::Array(HeapRef::try_new(array.try_with_values_like(values)?)?);
        for pending in direct {
            self.work[pending].container = copy.clone();
        }
        self.active.remove(&identity);
        self.copies.try_reserve(1).map_err(|_| exhausted())?;
        self.copies.insert(identity, copy.clone());
        Ok((copy, None))
    }

    fn record(
        &mut self,
        value: &Value,
        shapes: &[(String, CloneShape)],
        depth: usize,
    ) -> Result<(Value, Option<usize>), RuntimeError> {
        let Value::Record(record) = value else {
            return Err(mismatch());
        };
        // Values are taken before copying them, so no borrow outlives a field.
        let mut values = Vec::new();
        values
            .try_reserve_exact(shapes.len())
            .map_err(|_| exhausted())?;
        if record.try_fields_len()? != shapes.len() {
            return Err(mismatch());
        }
        for (name, _) in shapes {
            values.push(record.try_get_field(name)?.ok_or_else(mismatch)?);
        }
        let mut fields = HashMap::new();
        fields.try_reserve(shapes.len()).map_err(|_| exhausted())?;
        let mut direct = Vec::new();
        for ((name, shape), item) in shapes.iter().zip(values) {
            let (copy, pending) = self.copy(&item, shape, Position::Field(name), depth)?;
            if let Some(pending) = pending {
                direct.try_reserve(1).map_err(|_| exhausted())?;
                direct.push(pending);
            }
            fields.insert(name.clone(), copy);
        }
        let copy: RecordValue = record.try_with_fields_like(fields)?;
        let copy = Value::Record(HeapRef::try_new(copy)?);
        for pending in direct {
            self.work[pending].container = copy.clone();
        }
        Ok((copy, None))
    }
}

fn is_scalar(value: &Value) -> bool {
    matches!(
        value,
        Value::Int(_)
            | Value::UInt(_)
            | Value::BigInt(_)
            | Value::Float(_)
            | Value::Bool(_)
            | Value::Char(_)
            | Value::Nil
            | Value::Str(_)
            | Value::Error(_)
    )
}

/// Returns the work list of a composed clone: first an array holding the copy,
/// then a container, a position and an implementation index for every value that
/// a `Clone` implementation must replace, in left-to-right depth-first order.
/// An Error value is returned as it is.
pub(super) fn clone_collect(value: &Value, shape: &str) -> Result<Value, RuntimeError> {
    if matches!(value, Value::Error(_)) {
        return Ok(value.clone());
    }
    let shape =
        CloneShape::decode(shape).ok_or(RuntimeError::InvalidArgument { op: "clone shape" })?;
    let mut traversal = Traversal::default();
    let (copy, root) = traversal.copy(value, &shape, Position::Index(0), 0)?;
    let root_box = Value::Array(HeapRef::try_new(ArrayValue::dynamic(vec![copy]))?);
    if let Some(root) = root {
        traversal.work[root].container = root_box.clone();
    }
    let mut list = Vec::new();
    traversal
        .work
        .len()
        .checked_mul(3)
        .and_then(|length| list.try_reserve_exact(length + 1).ok())
        .ok_or_else(exhausted)?;
    list.push(root_box);
    for pending in traversal.work {
        list.push(pending.container);
        list.push(pending.key);
        list.push(Value::Int(pending.implementation as i64));
    }
    Ok(Value::Array(HeapRef::try_new(ArrayValue::dynamic(list))?))
}

/// The clone of a value built only from containers and scalars.
pub(super) fn structural(value: &Value) -> Result<Value, RuntimeError> {
    clone_value(value, &mut HashSet::new(), &mut HashMap::new(), 0)
}

fn clone_value(
    value: &Value,
    active: &mut HashSet<usize>,
    copies: &mut HashMap<usize, Value>,
    depth: usize,
) -> Result<Value, RuntimeError> {
    match value {
        Value::Array(array) => {
            let identity = array.identity();
            if let Some(copy) = copies.get(&identity) {
                return Ok(copy.clone());
            }
            active.try_reserve(1).map_err(|_| exhausted())?;
            if depth >= MAX_CLONE_DEPTH || !active.insert(identity) {
                return Err(exhausted());
            }
            let result = (|| {
                let source = array.try_borrow().map_err(|_| borrowed())?;
                let mut values = Vec::new();
                values
                    .try_reserve_exact(source.len())
                    .map_err(|_| exhausted())?;
                for item in source.iter() {
                    values.push(clone_value(item, active, copies, depth + 1)?);
                }
                drop(source);
                let copy = array.try_with_values_like(values)?;
                Ok(Value::Array(HeapRef::try_new(copy)?))
            })();
            active.remove(&identity);
            if let Ok(copy) = &result {
                copies.try_reserve(1).map_err(|_| exhausted())?;
                copies.insert(identity, copy.clone());
            }
            result
        }
        value if is_scalar(value) => Ok(value.clone()),
        _ => Err(mismatch()),
    }
}

#[cfg(test)]
mod tests {
    use super::{CloneShape, MAX_CLONE_DEPTH, clone_collect, structural};
    use crate::error::RuntimeError;
    use crate::heap::HeapRef;
    use crate::value::{ArrayValue, Value};

    fn array(values: Vec<Value>) -> Value {
        Value::Array(HeapRef::try_new(ArrayValue::dynamic(values)).unwrap())
    }

    fn items(value: &Value) -> Vec<Value> {
        let Value::Array(array) = value else {
            panic!("expected an array, got {value:?}");
        };
        array.try_borrow().unwrap().clone()
    }

    fn identity(value: &Value) -> usize {
        let Value::Array(array) = value else {
            panic!("expected an array, got {value:?}");
        };
        array.identity()
    }

    #[test]
    fn shapes_survive_their_encoding() {
        let shape = CloneShape::Fields(vec![
            ("0".into(), CloneShape::Scalar),
            (
                "n\u{e4}me)".into(),
                CloneShape::Tuple(vec![
                    CloneShape::Nullable(Box::new(CloneShape::Leaf(12))),
                    CloneShape::Array(Box::new(CloneShape::Scalar)),
                ]),
            ),
        ]);
        assert_eq!(CloneShape::decode(&shape.encode()), Some(shape));
    }

    #[test]
    fn malformed_shapes_are_rejected() {
        let deep = "a".repeat(100_000) + "s";
        for text in [
            "",
            "x",
            "a",
            "t(",
            "t(s",
            "l",
            "l;",
            "l99999999999999999999;",
            "f(",
            "f(9:as)",
            "f(1:\u{e4}s)",
            "ss",
            &deep,
        ] {
            assert_eq!(CloneShape::decode(text), None, "{text:.20}");
        }
        let error = clone_collect(&array(Vec::new()), "x").unwrap_err();
        assert!(matches!(
            error,
            RuntimeError::InvalidArgument { op: "clone shape" }
        ));
    }

    #[test]
    fn cycles_and_deep_nesting_are_resource_limits() {
        let exhausted = |result: Result<Value, RuntimeError>| {
            matches!(
                result,
                Err(RuntimeError::ResourceLimit { resource: "clone" })
            )
        };
        let cycle = array(vec![Value::Nil]);
        let Value::Array(inner) = &cycle else {
            unreachable!()
        };
        inner.try_set(0, cycle.clone()).unwrap();
        let shape = "a".repeat(MAX_CLONE_DEPTH + 2) + "s";
        assert!(exhausted(structural(&cycle)));
        assert!(exhausted(clone_collect(&cycle, &shape)));
        let mut nested = array(Vec::new());
        for _ in 0..MAX_CLONE_DEPTH {
            nested = array(vec![nested]);
        }
        assert!(exhausted(structural(&nested)));
        assert!(exhausted(clone_collect(&nested, &shape)));
    }

    #[test]
    fn the_work_list_names_every_leaf_position_of_the_copy_in_order() {
        let shared = array(vec![Value::Int(1), Value::Nil]);
        let source = array(vec![shared.clone(), array(vec![Value::Int(2)]), shared]);
        let list = items(&clone_collect(&source, "aanl0;").unwrap());
        let copy = items(&list[0])[0].clone();
        let rows = items(&copy);
        assert_eq!(identity(&rows[0]), identity(&rows[2]));
        assert_ne!(identity(&rows[0]), identity(&items(&source)[0]));
        // The shared row is listed once, and its nil needs no call.
        assert_eq!(list.len(), 7);
        for (entry, row) in list[1..].chunks(3).zip([&rows[0], &rows[1]]) {
            assert_eq!(identity(&entry[0]), identity(row));
            assert!(matches!(entry[1..], [Value::Int(0), Value::Int(0)]));
        }
    }
}
