use {
    crate::wire::{
        Def,
        Problem,
        Report,
        Scope,
        Use,
    },
    rustc_hir::{
        HirId,
        def::{
            DefKind,
            Res,
        },
        def_id::{
            DefId,
            LocalDefId,
        },
        intravisit::Visitor,
    },
    rustc_middle::ty::{
        TyCtxt,
        TypeVisitableExt,
        print::{
            CrateNamePrefixGuard,
            NoTrimmedGuard,
            NoVisibleGuard,
        },
    },
    rustc_span::{
        Span,
        Symbol,
    },
    std::{
        collections::HashMap,
        path::{
            Component,
            PathBuf,
        },
    },
};

fn binding_key(tcx: TyCtxt<'_>, span: Span) -> Option<String> {
    let (path, line, col) = place(tcx, span)?;
    return Some(format!("binding:{}:{}:{}", path, line, col));
}

pub fn def_key(tcx: TyCtxt<'_>, def_id: DefId) -> String {
    let path = {
        let _no_trimmed = NoTrimmedGuard::new();
        let _no_visible = NoVisibleGuard::new();
        let _crate_name = CrateNamePrefixGuard::new();
        tcx.def_path_str(def_id)
    };
    let flavor = if !def_id.is_local() {
        "lib"
    } else if tcx.sess.is_test_crate() {
        "test"
    } else if tcx.crate_types().contains(&rustc_session::config::CrateType::Executable) {
        "bin"
    } else {
        "lib"
    };
    return format!("def:{}:{}", flavor, path);
}

pub fn generated(tcx: TyCtxt<'_>, def_id: LocalDefId) -> bool {
    let mut at = Some(def_id.to_def_id());
    while let Some(def_id) = at {
        let mut ctxt = tcx.def_span(def_id).ctxt();
        while !ctxt.is_root() {
            let expansion = ctxt.outer_expn_data();
            if !matches!(expansion.kind, rustc_span::ExpnKind::Desugaring(_)) {
                return true;
            }
            ctxt = expansion.call_site.ctxt();
        }
        at = tcx.opt_parent(def_id);
    }
    return false;
}

pub fn place(tcx: TyCtxt<'_>, span: Span) -> Option<(String, usize, usize)> {
    let span = span.source_callsite();
    let map = tcx.sess.source_map();
    let location = map.lookup_char_pos(span.lo());
    let path = location.file.name.clone().into_local_path()?;
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::new()).join(path)
    };
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            },
            Component::CurDir => { },
            other => out.push(other),
        }
    }
    return Some((out.display().to_string(), location.line, location.col.0 + 1));
}

pub fn scopes(tcx: TyCtxt<'_>, at: HirId) -> Vec<Scope> {
    let mut out = vec![];
    for (hir_id, node) in std::iter::once((at, tcx.hir_node(at))).chain(tcx.hir_parent_iter(at)) {
        match node {
            rustc_hir::Node::Block(block) => {
                if block.span.from_expansion() {
                    continue;
                }
                let Some((path, line, col)) = place(tcx, block.span) else {
                    continue;
                };
                let holder = tcx.parent_hir_id(hir_id);
                let body_of =
                    tcx
                        .parent_hir_node(holder)
                        .associated_body()
                        .filter(|(_, body)| tcx.hir_body(*body).value.hir_id == holder)
                        .map(|(owner, _)| owner);
                let label = match body_of.map(|owner| (owner, tcx.def_kind(owner))) {
                    Some((owner, DefKind::Fn)) => format!("function `{}`", tcx.item_name(owner.to_def_id())),
                    Some((owner, DefKind::AssocFn)) => format!("method `{}`", tcx.item_name(owner.to_def_id())),
                    Some((_, DefKind::Closure)) => format!("the closure body at line {}", line),
                    _ => format!("the block at line {}", line),
                };
                out.push(Scope {
                    key: format!("block:{}:{}:{}", path, line, col),
                    label: label,
                });
            },
            rustc_hir::Node::Item(item) => {
                out.push(Scope {
                    key: def_key(tcx, item.owner_id.to_def_id()),
                    label: String::new(),
                });
                if let rustc_hir::ItemKind::Impl(..) = item.kind {
                    let own = tcx.type_of(item.owner_id).instantiate_identity().ty_adt_def().map(|adt| adt.did());
                    if let Some(own) = own.filter(|own| own.is_local()) {
                        out.push(Scope {
                            key: def_key(tcx, own),
                            label: String::new(),
                        });
                    }
                }
            },
            rustc_hir::Node::ImplItem(rustc_hir::ImplItem { owner_id, .. }) |
            rustc_hir::Node::TraitItem(rustc_hir::TraitItem { owner_id, .. }) |
            rustc_hir::Node::ForeignItem(rustc_hir::ForeignItem { owner_id, .. }) => {
                out.push(Scope {
                    key: def_key(tcx, owner_id.to_def_id()),
                    label: String::new(),
                });
            },
            _ => { },
        }
    }
    out.reverse();
    return out;
}

pub struct Walk<'a, 'tcx> {
    pub generated: HashMap<LocalDefId, bool>,
    pub imports: HashMap<(LocalDefId, Symbol), Vec<(DefId, Vec<Res>)>>,
    pub in_const_arg: usize,
    pub in_or_pattern: usize,
    pub report: &'a mut Report,
    pub tcx: TyCtxt<'tcx>,
}

impl<'a, 'tcx> Walk<'a, 'tcx> {
    fn generated(&mut self, at: HirId) -> bool {
        let owner = self.tcx.hir_get_parent_item(at).def_id;
        let tcx = self.tcx;
        return *self.generated.entry(owner).or_insert_with(|| generated(tcx, owner));
    }

    fn record(&mut self, key: String, span: Span, at: HirId) {
        let site = match place(self.tcx, span) {
            Some((path, line, col)) => format!("{}:{}:{}", path, line, col),
            None => format!("{:?}", span),
        };
        let generated = span.from_expansion() || self.generated(at);
        let test = self.tcx.sess.is_test_crate() && key.starts_with("def:");
        self.report.uses.push(Use {
            scopes: scopes(self.tcx, at),
            key: key,
            site: site,
            generated: generated,
            test: test,
        });
    }

    fn record_def(&mut self, def_id: DefId, span: Span, at: HirId) {
        let key = def_key(self.tcx, def_id);
        self.record(key, span, at);
    }

    fn record_imports(&mut self, segments: &[rustc_hir::PathSegment<'tcx>], last: &[Res], at: HirId) {
        let here = self.tcx.parent_module(at).to_local_def_id();
        for (index, segment) in segments.iter().enumerate() {
            let module = match index {
                0 => here,
                _ => match segments[index - 1].res {
                    Res::Def(DefKind::Mod, module) => match module.as_local() {
                        Some(module) => module,
                        None => continue,
                    },
                    _ => continue,
                },
            };
            let Some(candidates) = self.imports.get(&(module, segment.ident.name)) else {
                continue;
            };
            let mut reached = vec![segment.res];
            if index + 1 == segments.len() {
                reached.extend_from_slice(last);
            }
            let through =
                candidates
                    .iter()
                    .filter(|(_, targets)| targets.iter().any(|target| reached.contains(target)))
                    .map(|(import, _)| *import)
                    .collect::<Vec<_>>();
            for import in through {
                self.record_def(import, segment.ident.span, at);
            }
        }
    }

    fn record_res(&mut self, res: Res, span: Span, at: HirId) {
        match res {
            Res::Def(_, def_id) => self.record_def(def_id, span, at),
            Res::Local(hir_id) => {
                let rustc_hir::Node::Pat(pat) = self.tcx.hir_node(hir_id) else {
                    return;
                };
                let rustc_hir::PatKind::Binding(_, _, ident, _) = pat.kind else {
                    return;
                };
                let Some(key) = binding_key(self.tcx, ident.span) else {
                    return;
                };
                self.record(key, span, at);
            },
            _ => { },
        }
    }

    fn typeck(&self, at: HirId) -> Option<&'tcx rustc_middle::ty::TypeckResults<'tcx>> {
        let root = self.tcx.typeck_root_def_id(at.owner.to_def_id()).as_local()?;
        if self.tcx.hir_maybe_body_owned_by(root).is_none() {
            return None;
        }
        return Some(self.tcx.typeck(root));
    }

    fn untyped(&mut self, span: Span, what: &str) {
        let Some((path, line, _)) = place(self.tcx, span) else {
            return;
        };
        self.report.problems.push(Problem {
            check: "types".to_string(),
            path: path,
            line: line,
            message: format!(
                "the compiler produced no type information for {}, so this code cannot be checked",
                what
            ),
        });
    }
}

impl<'a, 'tcx> Visitor<'tcx> for Walk<'a, 'tcx> {
    type NestedFilter = rustc_middle::hir::nested_filter::All;

    fn maybe_tcx(&mut self) -> Self::MaybeTyCtxt {
        return self.tcx;
    }

    fn visit_anon_const(&mut self, konst: &'tcx rustc_hir::AnonConst) {
        self.in_const_arg += 1;
        rustc_hir::intravisit::walk_anon_const(self, konst);
        self.in_const_arg -= 1;
    }

    fn visit_const_arg(&mut self, konst: &'tcx rustc_hir::ConstArg<'tcx, rustc_hir::AmbigArg>) {
        self.in_const_arg += 1;
        rustc_hir::intravisit::walk_const_arg(self, konst);
        self.in_const_arg -= 1;
    }

    fn visit_expr(&mut self, expr: &'tcx rustc_hir::Expr<'tcx>) {
        let Some(typeck) = self.typeck(expr.hir_id) else {
            if self.in_const_arg == 0 {
                self.untyped(expr.span, "an expression");
            }
            rustc_hir::intravisit::walk_expr(self, expr);
            return;
        };
        match typeck.expr_ty_opt(expr) {
            Some(ty) => {
                if ty.references_error() {
                    self.untyped(expr.span, "an expression");
                }
            },
            None => {
                if self.in_const_arg == 0 {
                    self.untyped(expr.span, "an expression");
                }
            },
        }
        match expr.kind {
            rustc_hir::ExprKind::Path(rustc_hir::QPath::TypeRelative(..)) => {
                let rustc_hir::ExprKind::Path(ref qpath) = expr.kind else {
                    unreachable!();
                };
                self.record_res(typeck.qpath_res(qpath, expr.hir_id), expr.span, expr.hir_id);
            },
            rustc_hir::ExprKind::MethodCall(segment, ..) => {
                match typeck.type_dependent_def_id(expr.hir_id) {
                    Some(def_id) => self.record_def(def_id, segment.ident.span, expr.hir_id),
                    None => self.untyped(expr.span, "a method call"),
                }
            },
            rustc_hir::ExprKind::Field(receiver, ident) => {
                let written = match self.tcx.parent_hir_node(expr.hir_id) {
                    rustc_hir::Node::Expr(
                        rustc_hir::Expr { kind: rustc_hir::ExprKind::Assign(target, ..), .. },
                    ) => target.hir_id ==
                        expr.hir_id,
                    _ => false,
                };
                if written {
                    rustc_hir::intravisit::walk_expr(self, expr);
                    return;
                }
                let receiver_ty = typeck.expr_ty_adjusted(receiver);
                if let rustc_middle::ty::Adt(adt, _) = receiver_ty.peel_refs().kind() {
                    let index = typeck.field_index(expr.hir_id);
                    if let Some(field) = adt.non_enum_variant().fields.get(index) {
                        self.record_def(field.did, ident.span, expr.hir_id);
                    }
                }
            },
            _ => { },
        }
        rustc_hir::intravisit::walk_expr(self, expr);
    }

    fn visit_item(&mut self, item: &'tcx rustc_hir::Item<'tcx>) {
        if let rustc_hir::ItemKind::Use(path, _) = item.kind {
            let last = path.res.present_items().collect::<Vec<_>>();
            self.record_imports(path.segments, &last, item.hir_id());
            return;
        }
        rustc_hir::intravisit::walk_item(self, item);
    }

    fn visit_pat(&mut self, pat: &'tcx rustc_hir::Pat<'tcx>) {
        if let rustc_hir::PatKind::Or(alternatives) = pat.kind {
            for (index, alternative) in alternatives.iter().enumerate() {
                if index > 0 {
                    self.in_or_pattern += 1;
                }
                self.visit_pat(alternative);
                if index > 0 {
                    self.in_or_pattern -= 1;
                }
            }
            return;
        }
        let read = match pat.kind {
            rustc_hir::PatKind::Struct(qpath, fields, _) => Some(
                (
                    qpath,
                    fields
                        .iter()
                        .map(|field| (Some(field.hir_id), field.pat, field.ident.span))
                        .collect::<Vec<_>>(),
                ),
            ),
            rustc_hir::PatKind::TupleStruct(qpath, positional, _) => Some(
                (qpath, positional.iter().map(|inner| (None, inner, inner.span)).collect()),
            ),
            _ => None,
        };
        if let (Some((qpath, fields)), Some(typeck)) = (read, self.typeck(pat.hir_id)) {
            let res = typeck.qpath_res(&qpath, pat.hir_id);
            if let rustc_middle::ty::Adt(adt, _) = typeck.pat_ty(pat).peel_refs().kind() {
                let variant = adt.variant_of_res(res);
                let rest = match pat.kind {
                    rustc_hir::PatKind::TupleStruct(_, _, rest) => rest.as_opt_usize(),
                    _ => None,
                };
                let count = fields.len();
                for (position, (field_id, inner, span)) in fields.into_iter().enumerate() {
                    if matches!(inner.kind, rustc_hir::PatKind::Wild) {
                        continue;
                    }
                    let index = match field_id {
                        Some(field_id) => typeck.field_index(field_id).as_usize(),
                        None => match rest {
                            Some(rest) if position >= rest => variant.fields.len() - (count - position),
                            _ => position,
                        },
                    };
                    if let Some(field_def) = variant.fields.iter().nth(index) {
                        self.record_def(field_def.did, span, pat.hir_id);
                    }
                }
            }
        }
        if let rustc_hir::PatKind::Binding(_, _, ident, _) = pat.kind {
            if !ident.span.from_expansion() && self.in_or_pattern == 0 && !self.generated(pat.hir_id) {
                if let (Some(key), Some((path, line, _))) =
                    (binding_key(self.tcx, ident.span), place(self.tcx, ident.span)) {
                    let name = ident.name.to_string();
                    let exempt = name.starts_with('_') || name == "self";
                    self.report.defs.push(Def {
                        key: key,
                        kind: "binding".to_string(),
                        name: name,
                        path: path,
                        line: line,
                        lines: 0,
                        exempt: exempt,
                        inlinable: false,
                        movable: false,
                        scopes: vec![],
                    });
                }
            }
        }
        rustc_hir::intravisit::walk_pat(self, pat);
    }

    fn visit_path(&mut self, path: &rustc_hir::Path<'tcx>, id: HirId) {
        self.record_res(path.res, path.span, id);
        self.record_imports(path.segments, &[path.res], id);
        if let Some((_, parents)) = path.segments.split_last() {
            for segment in parents {
                self.record_res(segment.res, segment.ident.span, id);
            }
        }
        rustc_hir::intravisit::walk_path(self, path);
    }
}
