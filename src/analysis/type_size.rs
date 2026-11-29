//! Bounds on inferred types. A few declarations such as repeated
//! `const b = (a, a);` double a type each time, and the checker, the later
//! compiler phases, and diagnostics walk every part of a type.
use super::Type;

/// Parts of one inferred type. Every nested type counts, and a long nominal
/// name counts once more for each `NAME_BYTES_PER_PART` bytes.
const MAX_TYPE_PARTS: usize = 10_000;
/// Types nested inside each other.
const MAX_TYPE_DEPTH: usize = 256;
/// Types up to this size are not charged against the total.
const SMALL_TYPE_PARTS: usize = 256;
/// Parts of all larger types produced by one check of the program.
const MAX_LARGE_TYPE_PARTS: usize = 4_000_000;
const NAME_BYTES_PER_PART: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Excess {
    Size,
    Depth,
    Total,
}

impl Excess {
    pub(super) fn message(self) -> String {
        match self {
            Self::Size => format!("inferred type has more than {MAX_TYPE_PARTS} parts"),
            Self::Depth => format!("inferred type nests more than {MAX_TYPE_DEPTH} levels"),
            Self::Total => {
                format!("large inferred types have more than {MAX_LARGE_TYPE_PARTS} parts in total")
            }
        }
    }
}

/// The running total of one check.
#[derive(Default)]
pub(super) struct TypeBudget {
    large_parts: usize,
}

impl TypeBudget {
    /// Whether the total is spent, so that no further type is worth building.
    pub(super) fn is_exhausted(&self) -> bool {
        self.large_parts > MAX_LARGE_TYPE_PARTS
    }

    /// Accounts for one more use of a type, walking no more of it than the
    /// limit of one type. The result tells whether any part of it is unknown
    /// because of an earlier diagnostic.
    pub(super) fn charge(&mut self, ty: &Type) -> Result<bool, Excess> {
        let mut parts = 0;
        let mut poisoned = false;
        measure(ty, 1, &mut parts, &mut poisoned)?;
        if parts > SMALL_TYPE_PARTS {
            self.large_parts = self.large_parts.saturating_add(parts);
            if self.large_parts > MAX_LARGE_TYPE_PARTS {
                return Err(Excess::Total);
            }
        }
        Ok(poisoned)
    }
}

fn measure(ty: &Type, depth: usize, parts: &mut usize, poisoned: &mut bool) -> Result<(), Excess> {
    if depth > MAX_TYPE_DEPTH {
        return Err(Excess::Depth);
    }
    let name = match ty {
        Type::Struct(_, name, _) | Type::Enum(_, name) => name.len(),
        Type::Named(name) | Type::Generic(name) => name.len(),
        _ => 0,
    };
    *parts = parts.saturating_add(1 + name / NAME_BYTES_PER_PART);
    if *parts > MAX_TYPE_PARTS {
        return Err(Excess::Size);
    }
    match ty {
        Type::Nullable(inner) | Type::Array(inner) | Type::Task(inner) => {
            measure(inner, depth + 1, parts, poisoned)
        }
        Type::Tuple(items) | Type::Struct(_, _, items) => items
            .iter()
            .try_for_each(|item| measure(item, depth + 1, parts, poisoned)),
        Type::Function(parameters, result) => parameters
            .iter()
            .chain(std::iter::once(&**result))
            .try_for_each(|item| measure(item, depth + 1, parts, poisoned)),
        Type::Primitive(..)
        | Type::Nil
        | Type::Never
        | Type::EmptyArray
        | Type::Bytes
        | Type::StrBuf
        | Type::Handle
        | Type::Record
        | Type::Enum(..)
        | Type::Named(_)
        | Type::Generic(_)
        | Type::Dynamic
        | Type::ErrorValue => Ok(()),
        Type::Poison => {
            *poisoned = true;
            Ok(())
        }
    }
}
