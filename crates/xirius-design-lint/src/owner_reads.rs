//! 画面は、再生機と曲の状態を `Transport` と `Song` の口から読む。
//!
//! - 再生機の中身（`host()`・`host_mut()`）に触ってよいのは、曲を持つ PC だけの仕事
//!   （保存・プラグインの状態の取り込み・つなぎ直し・他社のプラグインの窓）。その場所は
//!   `design-lint.toml` の `[[host_only]]` に、ファイルごとの数と理由で固定する。読むだけの値は
//!   `Transport::readings` と `Transport` の読み取りの関数を通す。
//! - 履歴・保存・版の状態は `Song` の関数で聞く（`session().can_undo()` などと直に聞かない）。
//!   `begin_group` 系も `Song` の関数を通す。
//!
//! `impl Transport` の中（口そのもの）と試験のコードは見ない。
use crate::{Rule, scan::Hit};
use syn::{
    Expr, ExprMethodCall, ImplItemFn, ItemFn, ItemImpl, ItemMod, Type,
    visit::{self, Visit},
};

/// 再生機の中身に触る所の説明の頭。`design-lint.toml` の数で通すかを、これで見分ける。
pub(crate) const HOST_MARK: &str = "曲を持つ PC だけの仕事の口";

/// 再生機の中身を渡す関数。
const HOST: [&str; 2] = ["host", "host_mut"];

/// `session()` に直に聞いてはいけない、履歴・保存・版の状態。
const SESSION_READS: [&str; 15] = [
    "can_undo",
    "can_redo",
    "steps",
    "history",
    "unsaved",
    "last_step",
    "cursor",
    "is_dirty",
    "autosave_due",
    "plugin_edits_need_save",
    "take_write_failures",
    "disk_fingerprint",
    "disk_hash_is",
    "draft_project",
    "versions",
];

/// `session_mut()` で直に呼ばず、`Song` の関数を通す物。
const SESSION_GROUPS: [&str; 3] = ["begin_group", "begin_turn", "end_group"];

pub fn scan(file: &syn::File) -> Vec<Hit> {
    let mut scanner = Scanner { hits: Vec::new() };
    scanner.visit_file(file);
    scanner.hits
}

struct Scanner {
    hits: Vec<Hit>,
}

impl Scanner {
    fn hit(&mut self, call: &ExprMethodCall, message: String) {
        let pos = call.method.span().start();
        self.hits.push(Hit {
            line: pos.line,
            col: pos.column + 1,
            anchor: pos.line,
            rule: Rule::OwnerReads,
            message,
        });
    }
}

/// `impl Transport { … }`（口そのもの）。
fn is_transport(node: &ItemImpl) -> bool {
    node.trait_.is_none()
        && matches!(&*node.self_ty, Type::Path(p)
            if p.path.segments.last().is_some_and(|s| s.ident == "Transport"))
}

/// `….session()` か `….session_mut()` の呼び出しなら、その名前。
fn session_call(e: &Expr) -> Option<String> {
    let Expr::MethodCall(inner) = e else {
        return None;
    };
    let name = inner.method.to_string();
    (inner.args.is_empty() && (name == "session" || name == "session_mut")).then_some(name)
}

impl<'ast> Visit<'ast> for Scanner {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if !crate::scan::is_test_only(&node.attrs) {
            visit::visit_item_mod(self, node);
        }
    }
    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if !crate::scan::is_test_only(&node.attrs) {
            visit::visit_item_fn(self, node);
        }
    }
    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        if !crate::scan::is_test_only(&node.attrs) && !is_transport(node) {
            visit::visit_item_impl(self, node);
        }
    }
    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if !crate::scan::is_test_only(&node.attrs) {
            visit::visit_impl_item_fn(self, node);
        }
    }
    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        let name = call.method.to_string();
        if call.args.is_empty() && HOST.contains(&name.as_str()) {
            self.hit(
                call,
                format!(
                    "{HOST_MARK}（`{name}()`）。読むだけなら `transport.readings()` か \
                     Transport の読み取りの関数を通す（ホストだけの仕事なら design-lint.toml の \
                     host_only の数を直す）"
                ),
            );
        }
        match session_call(&call.receiver).as_deref() {
            Some("session") if SESSION_READS.contains(&name.as_str()) => self.hit(
                call,
                format!(
                    "履歴・保存の状態は `Song` の関数で聞く（`session().{name}()` と直に聞かない）"
                ),
            ),
            Some("session_mut") if SESSION_GROUPS.contains(&name.as_str()) => self.hit(
                call,
                format!("`session_mut().{name}()` でなく `Song` の `{name}()` を通す"),
            ),
            _ => {}
        }
        visit::visit_expr_method_call(self, call);
    }
}
