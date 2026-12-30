//! Changes the items of an array and keeps the comments between them.
//!
//! TOML has the comment after an item in the text before the next one. This gives each item its own comments back, so
//! they follow the item when it moves and go when it goes.

use toml_edit::{Array, RawString, Value};

/// An item with the text around it.
#[derive(Debug, Clone)]
struct Item {
    /// The line breaks, indentation, and comments above the item.
    above: String,
    value: Value,
    /// The rest of the item's last line, such as ` # why`.
    after: String,
}

/// Replaces the items of `array` with `new`. An item that stays keeps its comments, and so does one whose value changes in
/// place.
pub(super) fn replace_items(array: &mut Array, new: &Array) {
    let (head, old, foot) = take_apart(array);
    let above_new = old.last().map_or_else(String::new, |item| whitespace_of_last_line(&item.above));
    let new_line = old.iter().map(|item| whitespace_of_last_line(&item.above)).find(|above| above.contains('\n'));
    let new_line = new_line.unwrap_or_else(|| "\n".to_owned());
    let first_above = old.first().map_or_else(String::new, |item| item.above.clone());
    let mut kept: Vec<Option<Item>> = old.into_iter().map(Some).collect();
    let mut placed: Vec<Option<Item>> = new.iter().map(|value| take_equal(&mut kept, value)).collect();
    for (index, (item, value)) in placed.iter_mut().zip(new.iter()).enumerate() {
        if item.is_none() {
            let changed = (kept.len() == new.len()).then(|| kept.get_mut(index).and_then(Option::take)).flatten();
            let item_around =
                changed.unwrap_or(Item { above: above_new.clone(), value: value.clone(), after: String::new() });
            *item = Some(Item { value: value.clone(), ..item_around });
        }
    }
    array.clear();
    let mut before = head;
    for (index, item) in placed.into_iter().flatten().enumerate() {
        let is_inline = !item.above.contains(['\n', '#']);
        let above = match (is_inline, index) {
            // The rest of the line is a comment.
            _ if before.contains('#') && !item.above.contains('\n') => new_line.clone(),
            (true, 0) => first_above.clone(),
            (true, _) => " ".to_owned(),
            (false, _) => item.above,
        };
        let mut value = item.value;
        *value.decor_mut() = toml_edit::Decor::new(format!("{before}{above}"), "");
        array.push_formatted(value);
        before = item.after;
    }
    let ends_in_comment = before.contains('#') && !foot.contains('\n');
    array.set_trailing(if ends_in_comment { format!("{before}\n{foot}") } else { format!("{before}{foot}") });
}

/// Returns the text after the opening bracket on its line, the items, and the text before the closing bracket.
fn take_apart(array: &Array) -> (String, Vec<Item>, String) {
    let text = |raw: Option<&RawString>| raw.and_then(RawString::as_str).unwrap_or_default().to_owned();
    let mut head = String::new();
    let mut items: Vec<Item> = Vec::new();
    for value in array {
        let prefix = text(value.decor().prefix());
        let (end_of_line, above) = split_first_line(&prefix);
        items.last_mut().map_or(&mut head, |previous| &mut previous.after).push_str(end_of_line);
        items.push(Item { above: above.to_owned(), value: value.clone(), after: text(value.decor().suffix()) });
    }
    let trailing = text(Some(array.trailing()));
    let (end_of_line, foot) = split_first_line(&trailing);
    items.last_mut().map_or(&mut head, |last| &mut last.after).push_str(end_of_line);
    (head, items, foot.to_owned())
}

/// Splits `text` before its first line break. A `text` without one is the space after a comma, which belongs to the item
/// after it.
fn split_first_line(text: &str) -> (&str, &str) {
    text.find('\n').and_then(|end| text.split_at_checked(end)).unwrap_or(("", text))
}

fn whitespace_of_last_line(above: &str) -> String {
    above.rsplit_once('\n').map_or_else(|| above.to_owned(), |(_, indent)| format!("\n{indent}"))
}

/// Takes the first of `items` that holds `value`.
fn take_equal(items: &mut [Option<Item>], value: &Value) -> Option<Item> {
    items.iter_mut().find(|item| item.as_ref().is_some_and(|item| is_same(&item.value, value)))?.take()
}

/// Returns whether two values are the same data, however they are written.
fn is_same(one: &Value, other: &Value) -> bool {
    data(one) == data(other)
}

fn data(value: &Value) -> Option<toml::Value> {
    let bare = value.clone().decorated("", "").to_string();
    toml::from_str::<toml::Table>(&format!("value = {bare}")).ok()?.remove("value")
}
