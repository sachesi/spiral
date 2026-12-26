//! "Create Archive" dialog: name, one of the formats the installed tools can produce, and
//! a password for the formats that take one.

use gettextrs::gettext;

use crate::adw::prelude::*;
use crate::ops::archive::{Format, creatable_formats};
use crate::{adw, glib, gtk, prefs};

/// Resolves to the archive file name (with extension) and the password, if one was typed,
/// or None if cancelled.
pub async fn compress_dialog(
    parent: &impl IsA<gtk::Widget>,
    default_name: &str,
) -> Option<(String, Option<String>)> {
    let formats: Vec<Format> = creatable_formats();
    if formats.is_empty() {
        return None;
    }
    let name = adw::EntryRow::builder()
        .title(gettext("Archive _Name"))
        .use_underline(true)
        .text(default_name)
        .build();
    let labels: Vec<&str> = formats.iter().map(|f| f.extension).collect();
    let format = adw::ComboRow::builder()
        .title(gettext("_Format"))
        .use_underline(true)
        .model(&gtk::StringList::new(&labels))
        .subtitle(&formats[0].description)
        .build();
    // Only zip and 7z can be encrypted; the row is hidden for the others.
    let encryptable = |ext: &str| matches!(ext, ".zip" | ".7z");
    let password = adw::PasswordEntryRow::builder()
        .title(gettext("_Password"))
        .use_underline(true)
        .visible(encryptable(formats[0].extension))
        .build();
    format.connect_selected_notify({
        let formats = formats.clone();
        let password = password.clone();
        move |row| {
            if let Some(f) = formats.get(row.selected() as usize) {
                row.set_subtitle(&f.description);
                password.set_visible(encryptable(f.extension));
            }
        }
    });
    // Start with the format used last time, if its tools are still around.
    let settings = prefs::settings();
    let last = settings.string("compression-format");
    if let Some(i) = formats.iter().position(|f| f.extension[1..] == *last) {
        format.set_selected(i as u32);
    }
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&name);
    list.append(&format);
    list.append(&password);

    let dialog = adw::AlertDialog::builder()
        .heading(gettext("Create Archive"))
        .extra_child(&list)
        .close_response("cancel")
        .default_response("create")
        .build();
    dialog.add_responses(&[
        ("cancel", &gettext("_Cancel")),
        ("create", &gettext("C_reate")),
    ]);
    dialog.set_response_appearance("create", adw::ResponseAppearance::Suggested);
    let sync_valid = {
        let formats = formats.clone();
        glib::clone!(
            #[weak]
            dialog,
            #[weak]
            name,
            #[weak]
            format,
            move || {
                let ext = formats
                    .get(format.selected() as usize)
                    .map_or("", |f| f.extension);
                dialog.set_response_enabled("create", valid_archive_name(&name.text(), ext));
            }
        )
    };
    name.connect_changed(glib::clone!(
        #[strong]
        sync_valid,
        move |_| sync_valid()
    ));
    format.connect_selected_notify(glib::clone!(
        #[strong]
        sync_valid,
        move |_| sync_valid()
    ));
    sync_valid();
    name.connect_entry_activated(glib::clone!(
        #[weak]
        dialog,
        move |_| {
            if dialog.is_response_enabled("create") {
                dialog.emit_by_name::<()>("response", &[&"create"]);
                dialog.close();
            }
        }
    ));
    name.select_region(0, -1);
    if dialog.choose_future(Some(parent)).await != "create" {
        return None;
    }
    let ext = formats[format.selected() as usize].extension;
    let _ = settings.set_string("compression-format", &ext[1..]);
    let text = name.text();
    let text = text.trim();
    // A name typed with the extension already on it is left alone.
    let file_name = if text.ends_with(ext) {
        text.to_string()
    } else {
        format!("{text}{ext}")
    };
    let pass = password.text();
    let pass = (password.is_visible() && !pass.is_empty()).then(|| pass.to_string());
    Some((file_name, pass))
}

fn valid_archive_name(input: &str, ext: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed == "." || trimmed == ".." {
        return false;
    }
    if let Some(stem) = trimmed.strip_suffix(ext)
        && (stem.is_empty() || stem == "." || stem == "..")
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests;
