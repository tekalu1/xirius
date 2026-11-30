//! The editable name above a menu and the name input used by popup forms.

use super::{Action, Cell, Look};
use crate::settings::field::Field;
use crate::studio::Rect;
use xirius_design::{Layout, Space};

pub(super) fn heading(rect: Rect, name: &str, editable: bool) -> Cell {
    let cell = Cell::new(rect, Look::Note).text(name);
    if editable {
        cell.tip("名前を変更…").act(Action::CtxName)
    } else {
        cell
    }
}

pub(crate) fn input(rect: Rect, name: &str, field: Option<&Field>) -> Cell {
    let mut cell = Cell::new(rect, Look::Input)
        .field_or_text(field, name)
        .on(true);
    cell.name_field = true;
    cell
}

pub(super) fn with_confirm(
    rect: Rect,
    name: &str,
    field: Option<&Field>,
    action: Action,
) -> [Cell; 2] {
    let mut input = input(rect, name, field);
    input.name_confirm = true;
    let width = Layout::ICON_SIZE + 2.0 * Space::X2.px();
    let button = Rect::new(rect.right() - width, rect.y, width, rect.h);
    [
        input,
        Cell::new(button, Look::NameConfirm)
            .icon("check")
            .tip("確定")
            .spoken("確定")
            .act(action),
    ]
}
