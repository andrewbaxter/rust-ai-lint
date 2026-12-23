use {
    crate::{
        collect::{
            Walk,
            def_key,
            generated,
            place,
            scopes,
        },
        wire::{
            BINARY_PACKAGES_ENV,
            Def,
            Problem,
            Report,
            TESTED_TARGETS_ENV,
            report_name,
        },
    },
    rustc_hir::{
        def::DefKind,
        intravisit::Visitor,
    },
    rustc_middle::ty::TyCtxt,
    rustc_span::Span,
    std::{
        collections::HashMap,
        process::exit,
    },
};

pub struct Callbacks;

impl rustc_driver::Callbacks for Callbacks {
    fn after_analysis(
        &mut self,
        _compiler: &rustc_interface::interface::Compiler,
        tcx: TyCtxt<'_>,
    ) -> rustc_driver::Compilation {
        fn problem(
            tcx: TyCtxt<'_>,
            report: &mut Report,
            owner: rustc_hir::def_id::LocalDefId,
            check: &str,
            span: Span,
            message: String,
        ) {
            if span.from_expansion() || generated(tcx, owner) {
                return;
            }
            let Some((path, line, _)) = place(tcx, span) else {
                return;
            };
            report.problems.push(Problem {
                check: check.to_string(),
                path: path,
                line: line,
                message: message,
            });
        }

        let mut report = Report::default();
        let lowered = &tcx.hir_crate(()).owners;
        let local_defs =
            tcx
                .iter_local_def_id()
                .filter(
                    |def_id| matches!(
                        lowered.get(*def_id),
                        Some(rustc_hir::MaybeOwner::Owner(_) | rustc_hir::MaybeOwner::NonOwner(_))
                    ),
                )
                .collect::<Vec<_>>();
        {
            struct Checker<'a, 'tcx> {
                report: &'a mut Report,
                tcx: TyCtxt<'tcx>,
            }

            impl<'a, 'tcx> Checker<'a, 'tcx> {
                fn name(
                    &mut self,
                    owner: rustc_hir::def_id::LocalDefId,
                    span: Span,
                    name: &str,
                    kind: &str,
                    style: &str,
                    ok: bool,
                ) {
                    if ok {
                        return;
                    }
                    self.problem(owner, "naming", span, format!("{} `{}` should be {}", kind, name, style));
                }

                fn problem(&mut self, owner: rustc_hir::def_id::LocalDefId, check: &str, span: Span, message: String) {
                    problem(self.tcx, self.report, owner, check, span, message);
                }
            }

            impl<'a, 'tcx> Visitor<'tcx> for Checker<'a, 'tcx> {
                type NestedFilter = rustc_middle::hir::nested_filter::All;

                fn maybe_tcx(&mut self) -> Self::MaybeTyCtxt {
                    return self.tcx;
                }

                fn visit_expr(&mut self, expr: &'tcx rustc_hir::Expr<'tcx>) {
                    if let rustc_hir::ExprKind::Struct(_, fields, _) = expr.kind {
                        for field in fields {
                            if !field.is_shorthand {
                                continue;
                            }
                            let name = field.ident.name.to_string();
                            self.problem(
                                self.tcx.hir_get_parent_item(field.hir_id).def_id,
                                "shorthand",
                                field.ident.span,
                                format!("field `{0}` uses shorthand; write `{0}: {0}`", name),
                            );
                        }
                    }
                    rustc_hir::intravisit::walk_expr(self, expr);
                }

                fn visit_pat(&mut self, pat: &'tcx rustc_hir::Pat<'tcx>) {
                    if matches!(pat.kind, rustc_hir::PatKind::Struct(..) | rustc_hir::PatKind::TupleStruct(..)) &&
                        !pat.span.from_expansion() {
                        fn irrefutable<
                            'tcx,
                        >(typeck: &rustc_middle::ty::TypeckResults<'tcx>, pat: &rustc_hir::Pat<'tcx>) -> bool {
                            fn is_struct<
                                'tcx,
                            >(typeck: &rustc_middle::ty::TypeckResults<'tcx>, pat: &rustc_hir::Pat<'tcx>) -> bool {
                                return typeck.pat_ty(pat).ty_adt_def().is_some_and(|adt| adt.is_struct());
                            }

                            return match pat.kind {
                                rustc_hir::PatKind::Missing |
                                rustc_hir::PatKind::Wild |
                                rustc_hir::PatKind::Err(..) => true,
                                rustc_hir::PatKind::Binding(_, _, _, sub) => sub.is_none_or(
                                    |sub| irrefutable(typeck, sub),
                                ),
                                rustc_hir::PatKind::Box(inner) |
                                rustc_hir::PatKind::Deref(inner) |
                                rustc_hir::PatKind::Ref(inner, ..) => irrefutable(
                                    typeck,
                                    inner,
                                ),
                                rustc_hir::PatKind::Tuple(inner, _) => inner
                                    .iter()
                                    .all(|p| irrefutable(typeck, p)),
                                rustc_hir::PatKind::TupleStruct(_, inner, _) => {
                                    is_struct(typeck, pat) && inner.iter().all(|p| irrefutable(typeck, p))
                                },
                                rustc_hir::PatKind::Struct(_, fields, _) => {
                                    is_struct(typeck, pat) && fields.iter().all(|f| irrefutable(typeck, f.pat))
                                },
                                _ => false,
                            };
                        }

                        let typeck = self.tcx.typeck(self.tcx.hir_enclosing_body_owner(pat.hir_id));
                        if irrefutable(typeck, pat) {
                            let name =
                                typeck
                                    .pat_ty(pat)
                                    .ty_adt_def()
                                    .map(|adt| self.tcx.item_name(adt.did()).to_string())
                                    .unwrap_or_default();
                            self.problem(
                                self.tcx.hir_get_parent_item(pat.hir_id).def_id,
                                "destructuring",
                                pat.span,
                                format!(
                                    "struct `{}` is destructured but none of its fields are matched against; bind it to a name and use field access",
                                    name
                                ),
                            );
                        }
                    }
                    if let rustc_hir::PatKind::Binding(_, _, ident, _) = pat.kind {
                        let name = ident.name.to_string();
                        if !is_upper_camel(&name) {
                            self.name(
                                self.tcx.hir_get_parent_item(pat.hir_id).def_id,
                                ident.span,
                                &name,
                                "binding",
                                "snake_case",
                                is_snake(&name),
                            );
                        }
                    }
                    rustc_hir::intravisit::walk_pat(self, pat);
                }
            }

            fn is_snake(name: &str) -> bool {
                return !name.trim_start_matches('_').chars().any(|c| c.is_uppercase());
            }

            fn is_upper_camel(name: &str) -> bool {
                let name = name.trim_matches('_');
                if name.is_empty() {
                    return true;
                }
                if name.contains('_') {
                    return false;
                }
                return name.chars().next().map(|c| !c.is_lowercase()).unwrap_or(true);
            }

            let mut checker = Checker {
                tcx: tcx,
                report: &mut report,
            };
            for def_id in local_defs.iter().copied() {
                fn is_screaming(name: &str) -> bool {
                    return !name.trim_start_matches('_').chars().any(|c| c.is_lowercase());
                }

                if skipped(tcx, def_id) {
                    continue;
                }
                let kind = tcx.def_kind(def_id);
                let Some(name) = tcx.opt_item_name(def_id.to_def_id()) else {
                    continue;
                };
                let Some(span) = tcx.def_ident_span(def_id.to_def_id()) else {
                    continue;
                };
                let name = name.to_string();
                let name = name.strip_prefix("r#").unwrap_or(&name).to_string();
                match kind {
                    DefKind::Struct => checker.name(
                        def_id,
                        span,
                        &name,
                        "struct",
                        "UpperCamelCase",
                        is_upper_camel(&name),
                    ),
                    DefKind::Enum => checker.name(
                        def_id,
                        span,
                        &name,
                        "enum",
                        "UpperCamelCase",
                        is_upper_camel(&name),
                    ),
                    DefKind::Union => checker.name(
                        def_id,
                        span,
                        &name,
                        "union",
                        "UpperCamelCase",
                        is_upper_camel(&name),
                    ),
                    DefKind::Trait => checker.name(
                        def_id,
                        span,
                        &name,
                        "trait",
                        "UpperCamelCase",
                        is_upper_camel(&name),
                    ),
                    DefKind::TyAlias => {
                        checker.name(def_id, span, &name, "type alias", "UpperCamelCase", is_upper_camel(&name))
                    },
                    DefKind::Variant => {
                        checker.name(def_id, span, &name, "variant", "UpperCamelCase", is_upper_camel(&name))
                    },
                    DefKind::TyParam => {
                        let synthetic =
                            matches!(
                                tcx.hir_node_by_def_id(def_id),
                                rustc_hir::Node::GenericParam(
                                    rustc_hir::GenericParam {
                                        kind: rustc_hir::GenericParamKind::Type { synthetic: true, .. },
                                        ..
                                    }
                                )
                            );
                        if !synthetic {
                            checker.name(
                                def_id,
                                span,
                                &name,
                                "type parameter",
                                "UpperCamelCase",
                                is_upper_camel(&name),
                            )
                        }
                    },
                    DefKind::Fn => checker.name(def_id, span, &name, "function", "snake_case", is_snake(&name)),
                    DefKind::AssocFn => checker.name(def_id, span, &name, "method", "snake_case", is_snake(&name)),
                    DefKind::Mod => checker.name(def_id, span, &name, "module", "snake_case", is_snake(&name)),
                    DefKind::Field => checker.name(def_id, span, &name, "field", "snake_case", is_snake(&name)),
                    DefKind::Const { .. } | DefKind::AssocConst { .. } => {
                        checker.name(def_id, span, &name, "const", "SCREAMING_SNAKE_CASE", is_screaming(&name))
                    },
                    DefKind::Static { .. } => {
                        checker.name(def_id, span, &name, "static", "SCREAMING_SNAKE_CASE", is_screaming(&name))
                    },
                    DefKind::AssocTy => {
                        checker.name(
                            def_id,
                            span,
                            &name,
                            "associated type",
                            "UpperCamelCase",
                            is_upper_camel(&name),
                        )
                    },
                    DefKind::Macro(..) => checker.name(def_id, span, &name, "macro", "snake_case", is_snake(&name)),
                    _ => { },
                }
                let non_exhaustive = match kind {
                    DefKind::Enum => tcx.adt_def(def_id).is_variant_list_non_exhaustive(),
                    DefKind::Struct | DefKind::Union => {
                        tcx.adt_def(def_id).non_enum_variant().is_field_list_non_exhaustive()
                    },
                    DefKind::Variant => {
                        let adt = tcx.adt_def(tcx.parent(def_id.to_def_id()));
                        adt.variant_with_id(def_id.to_def_id()).is_field_list_non_exhaustive()
                    },
                    _ => false,
                };
                if non_exhaustive {
                    checker.problem(
                        def_id,
                        "non_exhaustive",
                        span,
                        format!("`{}` is marked `#[non_exhaustive]`; remove the attribute", name),
                    );
                }
                if kind == DefKind::Variant {
                    let rustc_hir::Node::Variant(variant) = tcx.hir_node_by_def_id(def_id) else {
                        continue;
                    };
                    let shape = match variant.data {
                        rustc_hir::VariantData::Unit(..) => None,
                        rustc_hir::VariantData::Tuple(fields, ..) if fields.len() == 1 => None,
                        rustc_hir::VariantData::Tuple(fields, ..) if fields.is_empty() => Some(
                            format!("variant `{}` has empty parentheses; write it as a unit variant", name),
                        ),
                        rustc_hir::VariantData::Tuple(..) => Some(
                            format!(
                                "variant `{0}` has several tuple fields; move them into a struct and write `{0}(TheStruct)`",
                                name
                            ),
                        ),
                        rustc_hir::VariantData::Struct { fields, .. } if fields.is_empty() => Some(
                            format!("variant `{}` has empty braces; write it as a unit variant", name),
                        ),
                        rustc_hir::VariantData::Struct { .. } => Some(
                            format!(
                                "variant `{0}` has named fields; move them into a struct and write `{0}(TheStruct)`",
                                name
                            ),
                        ),
                    };
                    if let Some(message) = shape {
                        checker.problem(def_id, "variants", span, message);
                    }
                }
            }
            tcx.hir_visit_all_item_likes_in_crate(&mut checker);
        }
        let map = tcx.sess.source_map();
        for def_id in local_defs.iter().copied() {
            #[allow(deprecated)]
            for attr in tcx.get_all_attrs(def_id.to_def_id()) {
                if !matches!(attr, rustc_hir::Attribute::Unparsed(..)) {
                    continue;
                }
                let span = attr.span();
                let Ok(text) = map.span_to_snippet(span) else {
                    continue;
                };
                let flat = text.split_whitespace().collect::<Vec<_>>().join("");
                let suppressing =
                    flat.starts_with("#[allow(") || flat.starts_with("#![allow(") ||
                        flat.starts_with("#[expect(") ||
                        flat.starts_with("#![expect(");
                if !suppressing {
                    continue;
                }
                let mut named = None;
                for lint in ["dead_code", "unused"] {
                    if flat.contains(lint) {
                        named = Some(lint);
                    }
                }
                let Some(lint) = named else {
                    continue;
                };
                problem(
                    tcx,
                    &mut report,
                    def_id,
                    "suppressions",
                    span,
                    format!("`{}` is silenced here; delete the code the warning is about instead", lint),
                );
            }
        }
        for owner in tcx.hir_body_owners() {
            fn diverges<
                'tcx,
            >(typeck: &rustc_middle::ty::TypeckResults<'tcx>, expr: &rustc_hir::Expr<'tcx>) -> bool {
                if typeck.expr_ty(expr).is_never() {
                    return true;
                }
                return match expr.kind {
                    rustc_hir::ExprKind::Ret(..) | rustc_hir::ExprKind::Become(..) => true,
                    rustc_hir::ExprKind::Break(..) | rustc_hir::ExprKind::Continue(..) => true,
                    rustc_hir::ExprKind::Block(block, _) => {
                        if let Some(tail) = block.expr {
                            diverges(typeck, tail)
                        } else if let Some(last) = block.stmts.last() {
                            match last.kind {
                                rustc_hir::StmtKind::Semi(expr) | rustc_hir::StmtKind::Expr(expr) => diverges(
                                    typeck,
                                    expr,
                                ),
                                _ => false,
                            }
                        } else {
                            false
                        }
                    },
                    rustc_hir::ExprKind::If(_, then, Some(other)) => {
                        diverges(typeck, then) && diverges(typeck, other)
                    },
                    rustc_hir::ExprKind::Match(_, arms, _) => {
                        !arms.is_empty() && arms.iter().all(|arm| diverges(typeck, arm.body))
                    },
                    _ => false,
                };
            }

            let kind = tcx.def_kind(owner);
            if !matches!(kind, DefKind::Fn | DefKind::AssocFn | DefKind::Closure) {
                continue;
            }
            let coroutine = tcx.coroutine_kind(owner);
            let async_block =
                matches!(coroutine, Some(rustc_hir::CoroutineKind::Desugared(_, rustc_hir::CoroutineSource::Block)));
            if kind == DefKind::Closure && coroutine.is_some() && !async_block {
                continue;
            }
            let value = tcx.hir_body_owned_by(owner).value;
            let value = match value.kind {
                rustc_hir::ExprKind::Closure(closure) if
                    matches!(
                        closure.kind,
                        rustc_hir::ClosureKind::Coroutine(
                            rustc_hir::CoroutineKind::Desugared(
                                _,
                                rustc_hir::CoroutineSource::Fn | rustc_hir::CoroutineSource::Closure,
                            ),
                        )
                    ) => {
                    let rustc_hir::ExprKind::Block(wrapper, _) = tcx.hir_body(closure.body).value.kind else {
                        continue;
                    };
                    let Some(wrapped) = wrapper.expr else {
                        continue;
                    };
                    match wrapped.kind {
                        rustc_hir::ExprKind::DropTemps(inner) => inner,
                        _ => wrapped,
                    }
                },
                _ => value,
            };
            let rustc_hir::ExprKind::Block(block, _) = value.kind else {
                continue;
            };
            let Some(tail) = block.expr else {
                continue;
            };
            if tail.span.from_expansion() {
                continue;
            }
            if tail.span == block.span || !block.span.contains(tail.span) {
                continue;
            }
            let Some(root) = tcx.typeck_root_def_id(owner.to_def_id()).as_local() else {
                continue;
            };
            let typeck = tcx.typeck(root);
            if typeck.expr_ty(tail).is_unit() {
                continue;
            }
            if diverges(typeck, tail) {
                continue;
            }
            let name = tcx.opt_item_name(owner.to_def_id()).map(|n| n.to_string()).unwrap_or_default();
            let described = match kind {
                DefKind::Fn => format!("function `{}`", name),
                DefKind::AssocFn => format!("method `{}`", name),
                _ if async_block => "this async block".to_string(),
                _ => "this closure".to_string(),
            };
            problem(
                tcx,
                &mut report,
                owner,
                "returns",
                tcx.def_ident_span(owner).unwrap_or(tcx.def_span(owner)),
                format!("{} hands back a value as a tail expression; write `return`", described),
            );
        }
        if !tcx.sess.opts.test {
            let in_binary_package =
                std::env::var(
                    "CARGO_MANIFEST_DIR",
                ).is_ok_and(
                    |dir| std::env::var(BINARY_PACKAGES_ENV)
                        .unwrap_or_default()
                        .lines()
                        .any(|package_dir| package_dir == dir),
                );
            let executable_only =
                in_binary_package ||
                    tcx.crate_types().iter().all(|kind| *kind == rustc_session::config::CrateType::Executable);
            let span_lines = |def_id: rustc_hir::def_id::LocalDefId| {
                let map = tcx.sess.source_map();
                let full = tcx.source_span(def_id).source_callsite();
                return map.lookup_char_pos(full.hi()).line + 1 - map.lookup_char_pos(full.lo()).line;
            };
            let mut impl_lines = HashMap::<rustc_hir::def_id::LocalDefId, usize>::new();
            for def_id in local_defs.iter().copied() {
                if !matches!(tcx.def_kind(def_id), DefKind::Impl { .. }) || generated(tcx, def_id) {
                    continue;
                }
                let own =
                    tcx.type_of(def_id).instantiate_identity().ty_adt_def().and_then(|adt| adt.did().as_local());
                if let Some(own) = own {
                    *impl_lines.entry(own).or_default() += span_lines(def_id);
                }
            }
            for def_id in local_defs.iter().copied() {
                let kind = tcx.def_kind(def_id);
                let described = match kind {
                    DefKind::Fn => "function",
                    DefKind::AssocFn => "method",
                    DefKind::Const { .. } | DefKind::AssocConst { .. } => "const",
                    DefKind::Static { .. } => "static",
                    DefKind::TyAlias => "type alias",
                    DefKind::Trait => "trait",
                    DefKind::Struct | DefKind::Enum | DefKind::Union => "type",
                    DefKind::Field => "field",
                    DefKind::Variant => "variant",
                    _ => continue,
                };
                let Some(name) = tcx.opt_item_name(def_id.to_def_id()) else {
                    continue;
                };
                if generated(tcx, def_id) {
                    continue;
                }
                let span = tcx.def_span(def_id);
                let Some((path, line, _)) = place(tcx, span) else {
                    continue;
                };
                let name = name.to_string();
                let exempt = (|| {
                    if name.starts_with('_') {
                        return true;
                    }
                    if tcx.entry_fn(()).map(|(entry, _)| entry == def_id.to_def_id()).unwrap_or(false) {
                        return true;
                    }
                    #[allow(deprecated)]
                    for attr in tcx.get_all_attrs(def_id.to_def_id()) {
                        let Some(attr_name) = attr.name() else {
                            continue;
                        };
                        let reached_from_outside =
                            [
                                "test",
                                "rustc_test_marker",
                                "bench",
                                "no_mangle",
                                "export_name",
                                "proc_macro",
                                "proc_macro_derive",
                                "proc_macro_attribute",
                            ].contains(&attr_name.as_str());
                        if reached_from_outside {
                            return true;
                        }
                    }
                    if matches!(kind, DefKind::AssocFn | DefKind::AssocConst { .. }) {
                        let container = tcx.parent(def_id.to_def_id());
                        if tcx.def_kind(container) == DefKind::Trait {
                            return true;
                        }
                        if matches!(tcx.def_kind(container), DefKind::Impl { of_trait: true }) {
                            return true;
                        }
                    }
                    return !executable_only && tcx.effective_visibilities(()).is_exported(def_id);
                })();
                let (inlinable, movable) = match kind {
                    DefKind::Fn | DefKind::Const { .. } => (true, true),
                    DefKind::AssocFn | DefKind::AssocConst { .. } => (true, false),
                    DefKind::Static { mutability, .. } => {
                        let plain_data =
                            mutability == rustc_ast::Mutability::Not &&
                                tcx
                                    .type_of(def_id)
                                    .instantiate_identity()
                                    .is_freeze(tcx, rustc_middle::ty::TypingEnv::post_analysis(tcx, def_id));
                        (plain_data, true)
                    },
                    DefKind::Struct | DefKind::Enum | DefKind::Union | DefKind::TyAlias | DefKind::Trait => (
                        false,
                        true,
                    ),
                    _ => (false, false),
                };
                let lines = match kind {
                    DefKind::Fn |
                    DefKind::AssocFn |
                    DefKind::Struct |
                    DefKind::Enum |
                    DefKind::Union |
                    DefKind::Trait => span_lines(
                        def_id,
                    ) +
                        impl_lines.get(&def_id).copied().unwrap_or(0),
                    _ => 0,
                };
                report.defs.push(Def {
                    key: def_key(tcx, def_id.to_def_id()),
                    kind: described.to_string(),
                    name: name,
                    path: path,
                    line: line,
                    lines: lines,
                    exempt: exempt,
                    inlinable: inlinable,
                    movable: movable,
                    scopes: match movable {
                        true => scopes(tcx, tcx.local_def_id_to_hir_id(def_id)),
                        false => vec![],
                    },
                });
            }
            for item_id in tcx.hir_crate_items(()).free_items().filter(|_| executable_only) {
                let item = tcx.hir_item(item_id);
                let rustc_hir::ItemKind::Use(path, rustc_hir::UseKind::Single(ident)) = item.kind else {
                    continue;
                };
                if generated(tcx, item.owner_id.def_id) || ident.name.as_str().starts_with('_') {
                    continue;
                }
                if !tcx.effective_visibilities(()).is_exported(item.owner_id.def_id) {
                    continue;
                }
                let unreachable_by_path =
                    path
                        .res
                        .present_items()
                        .any(
                            |res| matches!(
                                res,
                                rustc_hir::def::Res::Def(DefKind::Trait | DefKind::TraitAlias | DefKind::Macro(..), _)
                            ),
                        );
                if unreachable_by_path {
                    continue;
                }
                let Some((path, line, _)) = place(tcx, ident.span) else {
                    continue;
                };
                report.defs.push(Def {
                    key: def_key(tcx, item.owner_id.to_def_id()),
                    kind: "public import".to_string(),
                    name: ident.name.to_string(),
                    path: path,
                    line: line,
                    lines: 0,
                    exempt: false,
                    inlinable: false,
                    movable: false,
                    scopes: vec![],
                });
            }
        }
        {
            let mut imports = HashMap::<_, Vec<_>>::new();
            for item_id in tcx.hir_crate_items(()).free_items() {
                let item = tcx.hir_item(item_id);
                let rustc_hir::ItemKind::Use(path, rustc_hir::UseKind::Single(ident)) = item.kind else {
                    continue;
                };
                if !tcx.effective_visibilities(()).is_exported(item.owner_id.def_id) {
                    continue;
                }
                let module = tcx.parent_module_from_def_id(item.owner_id.def_id).to_local_def_id();
                imports
                    .entry((module, ident.name))
                    .or_default()
                    .push((item.owner_id.to_def_id(), path.res.present_items().collect()));
            }
            let mut walk = Walk {
                tcx: tcx,
                imports: imports,
                report: &mut report,
                in_or_pattern: 0,
                in_const_arg: 0,
                generated: HashMap::new(),
            };
            tcx.hir_visit_all_item_likes_in_crate(&mut walk);
        }
        let Some(dir) = &tcx.sess.io.output_dir else {
            println!("rust-ai-lint: rustc was given no --out-dir to keep findings in");
            exit(1);
        };
        let at = dir.join(report_name(&tcx.sess.opts.cg.extra_filename));
        let written = serde_json::to_string(&report).map_err(|e| e.to_string()).and_then(|text| {
            return std::fs::write(&at, text).map_err(|e| e.to_string());
        });
        if let Err(e) = written {
            println!("rust-ai-lint: cannot write findings to {}: {}", at.display(), e);
            exit(1);
        }
        return rustc_driver::Compilation::Continue;
    }

    fn after_crate_root_parsing(
        &mut self,
        compiler: &rustc_interface::interface::Compiler,
        _krate: &mut rustc_ast::Crate,
    ) -> rustc_driver::Compilation {
        compiler
            .sess
            .psess
            .env_depinfo
            .lock()
            .insert(
                (
                    rustc_span::Symbol::intern(BINARY_PACKAGES_ENV),
                    std::env::var(BINARY_PACKAGES_ENV).ok().as_deref().map(rustc_span::Symbol::intern),
                ),
            );
        compiler
            .sess
            .psess
            .env_depinfo
            .lock()
            .insert(
                (
                    rustc_span::Symbol::intern(TESTED_TARGETS_ENV),
                    std::env::var(TESTED_TARGETS_ENV).ok().as_deref().map(rustc_span::Symbol::intern),
                ),
            );
        return rustc_driver::Compilation::Continue;
    }

    fn config(&mut self, config: &mut rustc_interface::interface::Config) {
        config.override_queries = Some(|_session, providers| {
            static DEFAULT_SHALLOW_LINT_LEVELS_ON: std
            ::sync
            ::OnceLock<for<'tcx> fn(TyCtxt<'tcx>, rustc_hir::OwnerId) -> rustc_middle::lint::ShallowLintLevelMap> =
                std::sync::OnceLock::new();
            DEFAULT_SHALLOW_LINT_LEVELS_ON.get_or_init(|| providers.queries.shallow_lint_levels_on);
            providers.queries.shallow_lint_levels_on = |tcx, owner| {
                let mut levels =
                    (DEFAULT_SHALLOW_LINT_LEVELS_ON.get().expect("query provider saved before use"))(tcx, owner);
                let allowed = match generated(tcx, owner.def_id) {
                    true => vec![rustc_lint_defs::LintId::of(rustc_lint_defs::builtin::WARNINGS)],
                    false if skipped(tcx, owner.def_id) => {
                        let store = rustc_lint::unerased_lint_store(tcx.sess);
                        ["dead_code", "non_snake_case", "non_camel_case_types", "non_upper_case_globals"]
                            .into_iter()
                            .flat_map(|name| store.find_lints(name).unwrap_or_default().to_vec())
                            .collect()
                    },
                    false => vec![],
                };
                for lint in allowed {
                    levels
                        .specs
                        .get_mut_or_insert_default(rustc_hir::ItemLocalId::ZERO)
                        .insert(lint, rustc_middle::lint::LevelAndSource {
                            level: rustc_lint_defs::Level::Allow,
                            lint_id: None,
                            src: rustc_middle::lint::LintLevelSource::Default,
                        });
                }
                return levels;
            };
        });
        if config.opts.test {
            return;
        }
        let rustc_session::config::Input::File(input) = &config.input else {
            return;
        };
        let input = input.canonicalize().unwrap_or_else(|_| input.clone());
        let tested =
            std::env::var(TESTED_TARGETS_ENV)
                .unwrap_or_default()
                .lines()
                .any(|target| std::path::Path::new(target).canonicalize().is_ok_and(|target| target == input));
        if tested {
            config
                .lint_caps
                .insert(
                    rustc_lint_defs::LintId::of(rustc_lint_defs::builtin::DEAD_CODE),
                    rustc_lint_defs::Level::Allow,
                );
        }
    }
}

fn skipped(tcx: TyCtxt<'_>, def_id: rustc_hir::def_id::LocalDefId) -> bool {
    if !tcx.sess.is_test_crate() {
        return false;
    }
    let mut at = Some(def_id.to_def_id());
    while let Some(def_id) = at {
        let directive = |line: &str, name: &str| {
            return line.trim().strip_prefix("//#").is_some_and(|text| text.trim() == name);
        };
        let span = tcx.def_span(def_id);
        if span.from_expansion() {
            return false;
        }
        let found = tcx.sess.source_map().lookup_byte_offset(span.lo());
        if let Some(src) = found.sf.src.as_deref() {
            let head = src.lines().take_while(|line| {
                let line = line.trim();
                return line.is_empty() || line.starts_with("//") || line.starts_with("#!");
            }).any(|line| directive(line, "rust-ai-lint-file-skip"));
            if head {
                return true;
            }
            let mut above = src.get(..found.pos.0 as usize).unwrap_or("").trim_end();
            loop {
                if above.ends_with(']') {
                    let mut depth = 0usize;
                    let opening = above.char_indices().rev().find(|(_, c)| {
                        match c {
                            ']' => depth += 1,
                            '[' => depth -= 1,
                            _ => { },
                        }
                        return depth == 0;
                    });
                    let Some(attr) = opening.and_then(|(index, _)| above[..index].strip_suffix('#')) else {
                        break;
                    };
                    above = attr.trim_end();
                    continue;
                }
                let (rest, line) = above.rsplit_once('\n').unwrap_or(("", above));
                if directive(line, "rust-ai-lint-skip") {
                    return true;
                }
                if !line.trim().starts_with("//") {
                    break;
                }
                above = rest.trim_end();
            }
        }
        at = tcx.opt_parent(def_id);
    }
    return false;
}
