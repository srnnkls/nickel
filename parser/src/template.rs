//! Templates: a whole file read as the body of a multiline string, imported with
//! `import "<path>" as 'Template`.
//!
//! A template evaluates to a function of a record, whose fields are the values its interpolations
//! name: `name = "%{name}"` becomes `fun values => let name = values.name in m%"name = "%{name}""%`.
//! A name the record lacks fails where the template uses it, as a missing field.

use std::collections::HashSet;

use crate::{
    ast::{
        Ast, AstAlloc, LetBinding, LetMetadata, Node, StringChunk,
        pattern::{Pattern, bindings::Bindings as _},
        primop::PrimOp,
        record::FieldPathElem,
    },
    identifier::{Ident, LocIdent},
    position::TermPos,
    traverse::{TraverseAlloc, TraverseControl},
};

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

    let mut names = Vec::new();
    collect_free(body, &HashSet::from([Ident::new("std")]), &mut names);

    // Each binding's value is outside the block's scope, so `values` names the argument even when
    // the template uses a value of that name.
    let values = LocIdent::new("values");
    let bindings = names.iter().copied().map(|name| LetBinding {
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

    let body = if names.is_empty() {
        body.clone()
    } else {
        Ast {
            node: alloc.let_block(bindings, body.clone(), false),
            pos,
        }
    };

    Ast {
        node: alloc.unary_fun(Pattern::any(values), body),
        pos,
    }
}

/// Collects the variables `ast` uses but does not bind, other than those in `bound`, in the order
/// they first occur.
fn collect_free<'ast, T>(ast: &'ast T, bound: &HashSet<Ident>, free: &mut Vec<LocIdent>)
where
    T: TraverseAlloc<'ast, Ast<'ast>>,
{
    ast.traverse_ref::<_, ()>(
        &mut |ast: &'ast Ast<'ast>, bound: &HashSet<Ident>| match &ast.node {
            Node::Var(id) => {
                note(*id, bound, free);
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
                    note(include.ident, bound, free);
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

fn note(id: LocIdent, bound: &HashSet<Ident>, free: &mut Vec<LocIdent>) {
    if !bound.contains(&id.ident()) && !free.iter().any(|seen| seen.ident() == id.ident()) {
        free.push(id);
    }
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
