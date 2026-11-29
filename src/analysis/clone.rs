//! `.clone()` composed over arrays, tuples and derived structs.
//!
//! The compiler alone implements `Clone` for arrays and tuples. A copy walks the
//! static type: primitives are shared, containers are copied, and every other
//! part is copied by the implementation proving that its type is `Clone`.
//! `extend P with Clone;` derives such an implementation field by field. The
//! plan recorded here drives both the mutability analysis, which applies the
//! effects of the selected methods, and code generation, which calls them.
use super::dispatch::PARAMETER_MARK;
use super::*;
use crate::runtime::clone::CloneShape;

/// One composed clone.
#[derive(Clone)]
pub(crate) struct ClonePlan {
    pub shape: CloneShape,
    /// The methods named by the leaf indices of the shape.
    pub leaves: Vec<CloneLeaf>,
}

/// The `clone` method of the implementation proving that a leaf is `Clone`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CloneLeaf {
    pub method: String,
    /// The requested instance of a method of a generic implementation.
    pub instance: Option<String>,
}

impl CloneLeaf {
    /// The function generated code calls.
    pub(crate) fn callee(&self) -> &str {
        self.instance.as_deref().unwrap_or(&self.method)
    }
}

/// Why a type has no plan.
enum Uncloneable {
    /// This part of the type implements no `Clone`.
    Part(Type),
    /// A diagnostic has been reported.
    Reported,
}

impl<'a> Checker<'a> {
    /// Rejects an extension that gives an array or tuple a `clone` of its own:
    /// the compiler alone composes it. The target is the resolved type, so
    /// aliases, computed types and nilable forms are covered.
    pub(super) fn declares_reserved_clone(
        &mut self,
        extension: &ExtendDecl,
        target: &Type,
    ) -> bool {
        if !matches!(target.non_nil(), Type::Array(_) | Type::Tuple(_)) {
            return false;
        }
        let method = extension
            .methods
            .iter()
            .find(|method| method.name == "clone");
        let implements_clone = extension.trait_name.as_deref() == Some(CLONE_TRAIT);
        if method.is_none() && !implements_clone {
            return false;
        }
        let name = extension.target.display();
        let (message, help) = match &extension.trait_name {
            _ if implements_clone => (
                format!("`Clone` cannot be implemented for `{name}`"),
                "implement `clone::Clone` for the element types, or wrap the value in a struct to copy it differently".to_owned(),
            ),
            Some(symbol) => {
                let declared = self
                    .access_facts
                    .symbol_names
                    .get(symbol)
                    .unwrap_or(symbol);
                (
                    format!("the method name `clone` is reserved on `{name}`"),
                    format!(
                        "rename the method in `{declared}`, or wrap the value in a struct declared in this module and implement the trait for it"
                    ),
                )
            }
            None => (
                format!("the method name `clone` is reserved on `{name}`"),
                "rename the method, or declare a free function instead".to_owned(),
            ),
        };
        let span = method
            .or_else(|| extension.methods.first())
            .and_then(|method| {
                let function = &method.function;
                function
                    .result_span
                    .as_ref()
                    .or_else(|| function.body.stmts.first().and_then(Stmt::span))
                    .or_else(|| function.body.tail.as_deref().and_then(Expr::span))
            });
        self.diagnostics.push(
            Diagnostic::new("E2001", message, span.cloned())
                .note("the compiler clones arrays and tuples element by element")
                .help(help),
        );
        true
    }

    /// Whether the compiler composes `Clone` for this type.
    pub(super) fn composes_clone(
        &self,
        ty: &Type,
        visiting: &mut HashSet<(Type, String, Vec<Type>)>,
    ) -> bool {
        match ty {
            Type::Primitive(_, _) | Type::Nil => true,
            Type::Array(element) | Type::Nullable(element) => {
                self.implements_trait_inner(element, CLONE_TRAIT, &[], visiting)
            }
            Type::Tuple(items) => items
                .iter()
                .all(|item| self.implements_trait_inner(item, CLONE_TRAIT, &[], visiting)),
            _ => false,
        }
    }

    /// The enum of a type known to hold one particular variant.
    fn enum_of_variant(&self, ty: &Type) -> Option<Type> {
        let Type::Enum(id, name) = ty else {
            return None;
        };
        self.variants.get(name)?;
        let (parent, _) = name.rsplit_once("::")?;
        Some(Type::Enum(*id, parent.to_owned()))
    }

    /// The first part of a type that is not `Clone`.
    fn uncloneable_part(&self, ty: &Type) -> Type {
        let parts: &[Type] = match ty {
            Type::Array(element) | Type::Nullable(element) => std::slice::from_ref(element),
            Type::Tuple(items) => items,
            _ => &[],
        };
        parts
            .iter()
            .find(|part| !self.implements_trait(part, CLONE_TRAIT, &[]))
            .map_or_else(|| ty.clone(), |part| self.uncloneable_part(part))
    }

    /// Checks `.clone()` on a value whose copy the compiler composes.
    pub(super) fn composed_clone(&mut self, expr: &Expr, receiver: &Type) -> Type {
        // Instances check their own types and record their own plans.
        if self.probe.is_some() {
            return receiver.clone();
        }
        let mut leaves = Vec::new();
        match self.clone_shape(receiver, &mut leaves, expr) {
            Ok(shape) => self.record_clone(expr, ClonePlan { shape, leaves }, receiver),
            Err(Uncloneable::Part(part)) => {
                self.reject_clone(receiver, &part, expr.span());
                Type::Poison
            }
            Err(Uncloneable::Reported) => Type::Poison,
        }
    }

    /// Checks the body of a derived `clone`: every field must be `Clone`.
    pub(super) fn derived_clone(&mut self, expr: &Expr, receiver: &Type) -> Type {
        let Type::Struct(id, name, type_arguments) = receiver else {
            // Registration has rejected a target that is not a struct.
            return Type::Poison;
        };
        let substitutions: HashMap<_, _> = self
            .struct_parameters
            .get(name)
            .into_iter()
            .flatten()
            .zip(type_arguments)
            .map(|(parameter, argument)| (parameter.name.clone(), argument.clone()))
            .collect();
        let declared = self.struct_fields[*id];
        let mut leaves = Vec::new();
        let mut fields = Vec::with_capacity(declared.len());
        let mut failed = false;
        for field in declared {
            let ty = field.ty.as_ref().map_or(Type::Dynamic, |ty| {
                self.substituted_type(ty, &substitutions)
            });
            if ty == Type::Poison {
                failed = true;
                continue;
            }
            // A probed template proves the fields from its bounds; its
            // instances then record their own plans.
            let shape = if self.probe.is_none() {
                self.clone_shape(&ty, &mut leaves, expr)
            } else if self.implements_trait(&ty, CLONE_TRAIT, &[]) {
                Ok(CloneShape::Scalar)
            } else {
                Err(Uncloneable::Part(self.uncloneable_part(&ty)))
            };
            match shape {
                Ok(shape) => fields.push((field.name.clone(), shape)),
                Err(Uncloneable::Part(part)) => {
                    failed = true;
                    self.reject_derived_field(receiver, &field.name, &ty, &part, expr.span());
                }
                Err(Uncloneable::Reported) => failed = true,
            }
        }
        if failed {
            return Type::Poison;
        }
        if self.probe.is_some() {
            return receiver.clone();
        }
        let shape = CloneShape::Fields(fields);
        self.record_clone(expr, ClonePlan { shape, leaves }, receiver)
    }

    fn record_clone(&mut self, expr: &Expr, plan: ClonePlan, receiver: &Type) -> Type {
        if self.in_comptime && plan.shape.is_composed() {
            self.error(
                "E4002",
                "comptime code cannot call runtime extension method `clone()`",
                expr.span(),
            );
            return Type::Poison;
        }
        let id = crate::mutability::expr_id(expr);
        let site = expression_site(self.current_function.as_deref(), expr);
        // A repeated pass over a body replaces what an earlier pass recorded.
        self.access_facts.structural_clones.remove(&id);
        self.access_facts.clone_plans.remove(&id);
        let native = if plan.shape.is_composed() {
            self.access_facts.clone_plans.insert(id, plan.clone());
            self.clone_plans.insert(site.clone(), plan);
            COMPOSED_CLONE
        } else {
            self.access_facts.structural_clones.insert(id);
            STRUCTURAL_CLONE
        };
        self.method_calls.insert(site, native.to_owned());
        receiver.clone()
    }

    fn clone_shape(
        &mut self,
        ty: &Type,
        leaves: &mut Vec<CloneLeaf>,
        expr: &Expr,
    ) -> Result<CloneShape, Uncloneable> {
        if matches!(ty, Type::Primitive(_, _) | Type::Nil) {
            return Ok(CloneShape::Scalar);
        }
        // An implementation for a nilable target also accepts nil.
        if let Some(method) = self.implementation_method(ty, CLONE_TRAIT, &[], "clone") {
            let leaf = self.clone_leaf(ty, method, expr)?;
            let index = leaves
                .iter()
                .position(|known| *known == leaf)
                .unwrap_or_else(|| {
                    leaves.push(leaf);
                    leaves.len() - 1
                });
            return Ok(CloneShape::Leaf(index));
        }
        Ok(match ty {
            Type::Nullable(inner) => match self.clone_shape(inner, leaves, expr)? {
                CloneShape::Scalar => CloneShape::Scalar,
                inner => CloneShape::Nullable(Box::new(inner)),
            },
            Type::Array(element) => {
                CloneShape::Array(Box::new(self.clone_shape(element, leaves, expr)?))
            }
            Type::Tuple(items) => CloneShape::Tuple(
                items
                    .iter()
                    .map(|item| self.clone_shape(item, leaves, expr))
                    .collect::<Result<_, _>>()?,
            ),
            _ => match self.enum_of_variant(ty) {
                Some(parent) => self.clone_shape(&parent, leaves, expr)?,
                None => return Err(Uncloneable::Part(ty.clone())),
            },
        })
    }

    /// Selects the method copying a leaf and requests its instance.
    fn clone_leaf(
        &mut self,
        ty: &Type,
        method: &'a ExtensionMethod,
        expr: &Expr,
    ) -> Result<CloneLeaf, Uncloneable> {
        let function = &method.function;
        let mut instance = None;
        if !function.type_params.is_empty() {
            let mut substitutions = HashMap::new();
            if let Some(extension) = self.generic_trait_implementations.iter().find(|extension| {
                extension
                    .methods
                    .iter()
                    .any(|candidate| std::ptr::eq(candidate, method))
            }) {
                let parameters = extension
                    .type_params
                    .iter()
                    .map(|parameter| parameter.name.as_str())
                    .collect();
                match_extension_type(&extension.target, ty, &parameters, &mut substitutions);
            }
            if let Some(parameter) = function
                .type_params
                .iter()
                .find(|parameter| !substitutions.contains_key(&parameter.name))
            {
                self.error(
                    "E2001",
                    format!(
                        "cannot infer generic type parameter `{}` of a composed `clone()`",
                        parameter.name
                    ),
                    expr.span(),
                );
                return Err(Uncloneable::Reported);
            }
            instance = self.request_specialization(function, &substitutions, expr.span());
            if instance.is_none() {
                return Err(Uncloneable::Reported);
            }
        }
        Ok(CloneLeaf {
            method: function.name.clone(),
            instance,
        })
    }

    /// Suggests how to make a nominal type `Clone`.
    pub(super) fn clone_help(&self, ty: &Type) -> Option<String> {
        match ty {
            Type::Struct(id, symbol, _) => {
                let name = Type::Struct(*id, symbol.clone(), Vec::new()).display();
                let parameters: Vec<_> = self
                    .struct_parameters
                    .get(symbol)
                    .into_iter()
                    .flatten()
                    .map(|parameter| parameter.name.as_str())
                    .collect();
                let declaration = if parameters.is_empty() {
                    format!("extend {name} with Clone;")
                } else {
                    let bounded: Vec<_> = parameters
                        .iter()
                        .map(|parameter| format!("{parameter}: type + Clone"))
                        .collect();
                    format!(
                        "extend[{}] {name}[{}] with Clone;",
                        bounded.join(", "),
                        parameters.join(", ")
                    )
                };
                Some(format!(
                    "derive it with `{declaration}` in the module declaring the struct, or implement `clone::Clone` for it"
                ))
            }
            Type::Enum(..) => Some(format!("implement `clone::Clone` for `{}`", ty.display())),
            _ => None,
        }
    }

    fn reject_clone(&mut self, receiver: &Type, part: &Type, span: Option<&SourceSpan>) {
        let part = part.non_nil();
        if part == Type::Poison {
            return;
        }
        let mut diagnostic = Diagnostic::new(
            "E2001",
            format!(
                "cannot clone `{}`: `{}` does not implement `Clone`",
                receiver.display(),
                part.display()
            ),
            span.cloned().or_else(|| self.location.clone()),
        );
        if let Some(help) = self.clone_help(&part) {
            diagnostic = diagnostic.help(help);
        }
        self.diagnostics.push(diagnostic);
    }

    fn reject_derived_field(
        &mut self,
        receiver: &Type,
        field: &str,
        ty: &Type,
        part: &Type,
        span: Option<&SourceSpan>,
    ) {
        let part = part.non_nil();
        let help = if *ty == Type::Dynamic {
            Some("annotate the field with a type that implements `Clone`".to_owned())
        } else if self.probed_parameter(&part).is_some() {
            Some("add a `+ Clone` bound to the type parameter".to_owned())
        } else {
            self.clone_help(&part)
        };
        // A probed template spells its type parameters as the source does.
        let name = |ty: &Type| ty.display().replace(PARAMETER_MARK, "");
        let mut diagnostic = Diagnostic::new(
            "E2001",
            format!(
                "cannot derive `Clone` for `{}`: field `{field}` of type `{}` does not implement `Clone`",
                name(receiver),
                name(ty)
            ),
            span.cloned().or_else(|| self.location.clone()),
        );
        if let Some(help) = help {
            diagnostic = diagnostic.help(help);
        }
        // The probe of a generic template keeps only these diagnostics.
        if self.probe.is_some() {
            self.probe_diagnostics.push(diagnostic);
        } else {
            self.diagnostics.push(diagnostic);
        }
    }

    /// Rejects a `with Trait;` implementation the compiler cannot derive.
    pub(super) fn accepts_derive(&mut self, extension: &'a ExtendDecl, target: &Type) -> bool {
        let Some(span) = extension.derive_span() else {
            return true;
        };
        let trait_name = extension.trait_name.as_deref().unwrap_or_default();
        if !self.traits.contains_key(trait_name) {
            // Registration reports a name that is not a trait.
            self.register_trait_implementation(target, trait_name, extension);
            return false;
        }
        if trait_name != CLONE_TRAIT {
            let name = self
                .access_facts
                .symbol_names
                .get(trait_name)
                .map_or(trait_name, String::as_str)
                .to_owned();
            self.diagnostics.push(
                Diagnostic::new(
                    "E2001",
                    format!("trait `{name}` cannot be derived"),
                    span.cloned(),
                )
                .help("only `clone::Clone` can be derived; write the methods of other traits"),
            );
            return false;
        }
        match target {
            Type::Struct(..) => true,
            // The annotation or the resolver has reported an unknown target.
            Type::Poison | Type::Named(_) => false,
            _ => {
                let mut diagnostic = Diagnostic::new(
                    "E2001",
                    format!(
                        "`Clone` can be derived only for structs, not `{}`",
                        target.display()
                    ),
                    span.cloned(),
                );
                if matches!(target, Type::Enum(..))
                    && let Some(help) = self.clone_help(target)
                {
                    diagnostic = diagnostic.help(help);
                }
                self.diagnostics.push(diagnostic);
                false
            }
        }
    }
}
