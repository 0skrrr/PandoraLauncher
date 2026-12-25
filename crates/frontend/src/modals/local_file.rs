//! Asks whether files from this computer replace the version that the instance has.

use std::{cell::RefCell, rc::Rc};

use bridge::{
    handle::BackendHandle,
    install::{ContentDownload, ContentInstall},
    local_file::OldVersion,
};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, h_flex, v_flex};

use crate::component::{pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_toggle::PxToggle};

/// Installs `content`, after asking about the files that have an old version.
pub fn open(
    content: ContentInstall,
    old_versions: Vec<Option<OldVersion>>,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    if old_versions.iter().all(Option::is_none) {
        crate::root::start_install(content, &backend_handle, window, cx);
        return;
    }

    let replace = Rc::new(RefCell::new(vec![true; old_versions.len()]));
    let old_versions: Rc<[Option<OldVersion>]> = old_versions.into();
    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let rows = old_versions.iter().enumerate().filter_map(|(index, old)| {
            let old = old.as_ref()?;
            let ContentDownload::File { path } = &content.files[index].download else {
                return None;
            };
            let filename = path.file_name()?.to_string_lossy().into_owned();
            let replace = replace.clone();
            let checked = replace.borrow()[index];
            Some(
                h_flex()
                    .w_full()
                    .gap_3()
                    .justify_between()
                    .child(v_flex().min_w_0().child(div().truncate().child(filename)).child(
                        div().text_sm().text_color(muted).child(if checked {
                            t::local_file::replaces(&old.name, &old.version, &old.filename)
                        } else {
                            t::local_file::next_to(&old.name, &old.version, &old.filename)
                        }),
                    ))
                    .child(PxToggle::new(("replace-old", index)).checked(checked).on_click(
                        move |checked, window, _| {
                            replace.borrow_mut()[index] = *checked;
                            window.refresh();
                        },
                    )),
            )
        });
        let rows: Vec<_> = rows.collect();

        let (content, old_versions, replace, backend_handle) =
            (content.clone(), old_versions.clone(), replace.clone(), backend_handle.clone());
        dialog.pixel_title(t::local_file::title(), cx).line_height(rems(1.25)).child(
            v_flex().w_full().gap_4().child(t::local_file::intro()).children(rows).child(
                h_flex().w_full().justify_end().child(
                    PxButton::new("add-local-files").primary().label(t::local_file::add()).on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            let files = content
                                .files
                                .iter()
                                .zip(&*old_versions)
                                .zip(&*replace.borrow())
                                .map(|((file, old), replace)| match old {
                                    Some(old) if *replace => old.replacement.clone(),
                                    Some(old) => old.addition.clone(),
                                    None => file.clone(),
                                })
                                .collect();
                            crate::root::start_install(
                                ContentInstall {
                                    files,
                                    ..content.clone()
                                },
                                &backend_handle,
                                window,
                                cx,
                            );
                        },
                    ),
                ),
            ),
        )
    });
}
