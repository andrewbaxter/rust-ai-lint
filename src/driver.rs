use {
    crate::{
        collect::{
            Walk,
            def_key,
            place,
            scopes,
        },
        style::{
            Checker,
            diverges,
            is_screaming,
            is_snake,
            is_upper_camel,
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
    rustc_hir::def::DefKind,
    rustc_middle::ty::TyCtxt,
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
            let mut checker = Checker {
                tcx: tcx,
                report: &mut report,
            };
            for def_id in local_defs.iter().copied() {
                let kind = tcx.def_kind(def_id);
                let Some(name) = tcx.opt_item_name(def_id.to_def_id()) else {
                    continue;
                };
                let Some(span) = tcx.def_ident_span(def_id.to_def_id()) else {
                    continue;
                };
                if span.from_expansion() {
                    continue;
                }
                let name = name.to_string();
                let name = name.strip_prefix("r#").unwrap_or(&name).to_string();
                match kind {
                    DefKind::Struct => checker.name(span, &name, "struct", "UpperCamelCase", is_upper_camel(&name)),
                    DefKind::Enum => checker.name(span, &name, "enum", "UpperCamelCase", is_upper_camel(&name)),
                    DefKind::Union => checker.name(span, &name, "union", "UpperCamelCase", is_upper_camel(&name)),
                    DefKind::Trait => checker.name(span, &name, "trait", "UpperCamelCase", is_upper_camel(&name)),
                    DefKind::TyAlias => {
                        checker.name(span, &name, "type alias", "UpperCamelCase", is_upper_camel(&name))
                    },
                    DefKind::Variant => {
                        checker.name(span, &name, "variant", "UpperCamelCase", is_upper_camel(&name))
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
                            checker.name(span, &name, "type parameter", "UpperCamelCase", is_upper_camel(&name))
                        }
                    },
                    DefKind::Fn => checker.name(span, &name, "function", "snake_case", is_snake(&name)),
                    DefKind::AssocFn => checker.name(span, &name, "method", "snake_case", is_snake(&name)),
                    DefKind::Mod => checker.name(span, &name, "module", "snake_case", is_snake(&name)),
                    DefKind::Field => checker.name(span, &name, "field", "snake_case", is_snake(&name)),
                    DefKind::Const { .. } | DefKind::AssocConst { .. } => {
                        checker.name(span, &name, "const", "SCREAMING_SNAKE_CASE", is_screaming(&name))
                    },
                    DefKind::Static { .. } => {
                        checker.name(span, &name, "static", "SCREAMING_SNAKE_CASE", is_screaming(&name))
                    },
                    DefKind::AssocTy => {
                        checker.name(span, &name, "associated type", "UpperCamelCase", is_upper_camel(&name))
                    },
                    DefKind::Macro(..) => checker.name(span, &name, "macro", "snake_case", is_snake(&name)),
                    _ => { },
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
                if span.from_expansion() {
                    continue;
                }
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
                let Some((path, line, _)) = place(tcx, span) else {
                    continue;
                };
                report.problems.push(Problem {
                    check: "suppressions".to_string(),
                    path: path,
                    line: line,
                    message: format!("`{}` is silenced here; delete the code the warning is about instead", lint),
                });
            }
        }
        for owner in tcx.hir_body_owners() {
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
            if tcx.def_span(owner).from_expansion() {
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
            let Some((path, line, _)) =
                place(tcx, tcx.def_ident_span(owner).unwrap_or(tcx.def_span(owner))) else {
                    continue;
                };
            let name = tcx.opt_item_name(owner.to_def_id()).map(|n| n.to_string()).unwrap_or_default();
            let described = match kind {
                DefKind::Fn => format!("function `{}`", name),
                DefKind::AssocFn => format!("method `{}`", name),
                _ if async_block => "this async block".to_string(),
                _ => "this closure".to_string(),
            };
            report.problems.push(Problem {
                check: "returns".to_string(),
                path: path,
                line: line,
                message: format!("{} hands back a value as a tail expression; write `return`", described),
            });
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
                let span = tcx.def_span(def_id);
                if span.from_expansion() {
                    continue;
                }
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
                    DefKind::Fn | DefKind::AssocFn => {
                        let map = tcx.sess.source_map();
                        let full = tcx.source_span(def_id).source_callsite();
                        map.lookup_char_pos(full.hi()).line + 1 - map.lookup_char_pos(full.lo()).line
                    },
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
                if item.span.from_expansion() || ident.name.as_str().starts_with('_') {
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
                generated: false,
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
