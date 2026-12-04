//! Templates: a whole file read as the body of a multiline string, imported with
//! `import "<path>" as 'Template`.
//!
//! A template evaluates to a function of a record, whose fields are the values its interpolations
//! name: `name = "%{name}"` becomes
//! `(fun values => let name = values.name in m%"name = "%{name}""%) | forall r. { name : String; r }
//! -> String`. A field's type is the first annotation a hole puts on the value itself, as in
//! `%{port | Number}`; else `String` when a hole interpolates the value bare, which fails for any
//! other type anyway; else `Dyn`.

use std::collections::HashSet;

use crate::{
    ast::{
        Annotation, Ast, AstAlloc, LetBinding, LetMetadata, Node, StringChunk,
        pattern::{Pattern, bindings::Bindings as _},
        primop::PrimOp,
        record::FieldPathElem,
        typ::Type,
    },
    identifier::{Ident, LocIdent},
    position::TermPos,
    traverse::{TraverseAlloc, TraverseControl},
    typ::{RecordRowF, RecordRowsF, TypeF, VarKind},
};

/// A value a template uses, and what its holes say about its type.
struct Free<'ast> {
    id: LocIdent,
    annotated: Option<Type<'ast>>,
    interpolated: bool,
}

impl<'ast> Free<'ast> {
    fn typ(&self) -> Type<'ast> {
        self.annotated.clone().unwrap_or_else(|| {
            let typ = if self.interpolated {
                TypeF::String
            } else {
                TypeF::Dyn
            };
            Type {
                typ,
                pos: self.id.pos,
            }
        })
    }
}

/// The function a template's chunks evaluate to.
pub fn mk_template<'ast>(
    alloc: &'ast AstAlloc,
    chunks: Vec<StringChunk<Ast<'ast>>>,
    pos: TermPos,
) -> Ast<'ast> {
    let body = alloc.alloc(Ast {
        node: alloc.string_chunks(chunks),
        pos,
    });

    let mut free = Vec::new();
    collect_free(body, &globals(), &mut free);

    // Each binding's value is outside the block's scope, so `values` names the argument even when
    // the template uses a value of that name.
    let values = LocIdent::new("values");
    let bindings = free.iter().map(|value| value.id).map(|name| LetBinding {
        pattern: Pattern::any(name),
        metadata: LetMetadata::default(),
        value: Ast {
            node: alloc.prim_op(
                PrimOp::RecordStatAccess(name),
                [Ast {
                    node: Node::Var(values),
                    pos: name.pos,
                }],
            ),
            pos: name.pos,
        },
        #[cfg(feature = "incremental-experimental")]
        semantic_hash: Default::default(),
    });

    let body = if free.is_empty() {
        body.clone()
    } else {
        Ast {
            node: alloc.let_block(bindings, body.clone(), false),
            pos,
        }
    };

    let fun = Ast {
        node: alloc.unary_fun(Pattern::any(values), body),
        pos,
    };

    Ast {
        node: alloc.annotated(alloc.annotation(None, [interface(alloc, &free, pos)]), fun),
        pos,
    }
}

/// The template's type: `forall r. { <value> : <type>, ..; r } -> String`.
fn interface<'ast>(alloc: &'ast AstAlloc, free: &[Free<'ast>], pos: TermPos) -> Type<'ast> {
    let rest = LocIdent::new("r");
    let rows = free.iter().rev().fold(
        alloc.record_rows(RecordRowsF::TailVar(rest)),
        |tail, value| {
            let Type { typ, pos } = value.typ();
            alloc.record_rows(RecordRowsF::Extend {
                row: RecordRowF {
                    id: value.id,
                    typ: alloc.type_data(typ, pos),
                },
                tail,
            })
        },
    );
    let arrow = TypeF::Arrow(
        alloc.type_data(TypeF::Record(rows.clone()), pos),
        alloc.type_data(TypeF::String, pos),
    );

    Type {
        typ: TypeF::Forall {
            var: rest,
            var_kind: VarKind::RecordRows {
                excluded: free.iter().map(|value| value.id.ident()).collect(),
            },
            body: alloc.type_data(arrow, pos),
        },
        pos,
    }
}

/// The names in scope in every template.
fn globals() -> HashSet<Ident> {
    HashSet::from([Ident::new("std")])
}

/// Collects the variables `ast` uses but does not bind, other than those in `bound`, in the order
/// they first occur.
fn collect_free<'ast, T>(ast: &'ast T, bound: &HashSet<Ident>, free: &mut Vec<Free<'ast>>)
where
    T: TraverseAlloc<'ast, Ast<'ast>>,
{
    ast.traverse_ref::<_, ()>(
        &mut |ast: &'ast Ast<'ast>, bound: &HashSet<Ident>| match &ast.node {
            Node::Var(id) => {
                note(*id, bound, free);
                TraverseControl::Continue
            }
            Node::Annotated { annot, inner } => {
                if let Node::Var(id) = inner.node
                    && let Some(value) = note(id, bound, free)
                    && value.annotated.is_none()
                {
                    value.annotated = closed(annot);
                }
                TraverseControl::Continue
            }
            Node::StringChunks(chunks) => {
                for chunk in chunks.iter() {
                    if let StringChunk::Expr(expr, _) = chunk
                        && let Node::Var(id) = expr.node
                        && let Some(value) = note(id, bound, free)
                    {
                        value.interpolated = true;
                    }
                }
                TraverseControl::Continue
            }
            Node::Fun { args, body } => {
                for arg in args.iter() {
                    collect_free(arg, bound, free);
                }
                collect_free(*body, &with(bound, args.iter().flat_map(bindings)), free);
                TraverseControl::SkipBranch
            }
            Node::Let {
                bindings: lets,
                body,
                rec,
            } => {
                let inner = with(bound, lets.iter().flat_map(|bind| bindings(&bind.pattern)));
                let outer = if *rec { &inner } else { bound };
                for bind in lets.iter() {
                    collect_free(&bind.pattern, outer, free);
                    collect_free(bind, outer, free);
                }
                collect_free(*body, &inner, free);
                TraverseControl::SkipBranch
            }
            Node::Record(record) => {
                let fields = record
                    .field_defs
                    .iter()
                    .filter_map(|def| def.path.first()?.try_as_ident())
                    .chain(record.includes.iter().map(|include| include.ident));
                let inner = with(bound, fields.map(|id| id.ident()));
                for include in record.includes {
                    let _ = note(include.ident, bound, free);
                    collect_free(&include.metadata.annotation, &inner, free);
                }
                for def in record.field_defs {
                    for elem in def.path {
                        if let FieldPathElem::Expr(name) = elem {
                            collect_free(name, bound, free);
                        }
                    }
                    collect_free(&def.metadata.annotation, &inner, free);
                    if let Some(value) = &def.value {
                        collect_free(value, &inner, free);
                    }
                }
                TraverseControl::SkipBranch
            }
            Node::Match(data) => {
                for branch in data.branches {
                    collect_free(&branch.pattern, bound, free);
                    let inner = with(bound, bindings(&branch.pattern));
                    if let Some(guard) = &branch.guard {
                        collect_free(guard, &inner, free);
                    }
                    collect_free(&branch.body, &inner, free);
                }
                TraverseControl::SkipBranch
            }
            _ => TraverseControl::Continue,
        },
        bound,
    );
}

/// The value `id` names, unless a template binds it.
fn note<'a, 'ast>(
    id: LocIdent,
    bound: &HashSet<Ident>,
    free: &'a mut Vec<Free<'ast>>,
) -> Option<&'a mut Free<'ast>> {
    if bound.contains(&id.ident()) {
        return None;
    }
    let index = match free.iter().position(|seen| seen.id.ident() == id.ident()) {
        Some(index) => index,
        None => {
            free.push(Free {
                id,
                annotated: None,
                interpolated: false,
            });
            free.len() - 1
        }
    };
    free.get_mut(index)
}

/// An annotation's first type, if it names nothing but globals: a type naming a template's values
/// or its local bindings has no meaning outside the template's body.
fn closed<'ast>(annot: &'ast Annotation<'ast>) -> Option<Type<'ast>> {
    let typ = annot.typ.as_ref().or(annot.contracts.first())?;
    let mut free = Vec::new();
    collect_free(typ, &globals(), &mut free);
    free.is_empty().then(|| typ.clone())
}

fn bindings(pattern: &Pattern<'_>) -> impl Iterator<Item = Ident> {
    pattern
        .bindings()
        .into_iter()
        .map(|binding| binding.id.ident())
}

fn with(bound: &HashSet<Ident>, names: impl IntoIterator<Item = Ident>) -> HashSet<Ident> {
    bound.iter().copied().chain(names).collect()
}
