use std::{ffi::c_void, sync::LazyLock};

use super::{
    super::{
        ffi::{Scratch, function},
        flex_style::CellSetters,
        page_model::GRID_COLUMNS,
        silent_typing_button,
        text_field::{self, FieldKind, Handle, Placeholder, TextFieldKit},
    },
    locate::{Heading, HeadingMake, ViewKit},
    messages::{
        BORROWED_TEXT, MessageArgument, MessageDefault, heading_text, message_hash, static_default,
    },
    rows::{RowText, ToggleVtable, toggle_vtable},
};

const GRID_CELL_PADDING: [[f32; 4]; GRID_COLUMNS] =
    [[0.75, 0.75, 0.75, 0.0], [0.75, 0.0, 0.75, 0.75]];
type HeadingText = (&'static str, &'static str);
static CARD_GAP: LazyLock<HeadingText> = LazyLock::new(|| heading_text("\u{2002}\u{2009}"));
const CARD_ROW_GAP: &str = "\u{200A}";

// Match Discord's sidebar surface (#323339). The colour is applied through
// GPUI's own native `bg` builder, so the switches and links remain real
// hosted controls rather than a click-through overlay.
#[cfg(windows)]
#[repr(C)]
struct Hsla {
    hue: f32,
    saturation: f32,
    lightness: f32,
    alpha: f32,
}

#[cfg(windows)]
const CARD_BACKGROUND: Hsla = Hsla {
    hue: 0.642_857_13,
    saturation: 0.065_420_56,
    lightness: 0.209_803_92,
    alpha: 1.0,
};
const ROW_PADDING: [f32; 4] = [0.5, 0.0, 0.5, 0.0];
pub(super) const TEXT_FIELD_PADDING: [f32; 4] = [0.75, 0.0, 0.75, 0.0];
const SEARCH_FIELD_PADDING: [f32; 4] = [0.75, 0.0, 0.25, 0.0];
const SECTION_SPACER: &str = " ";
const BACK_GAP_REMS: f32 = 0.5;
const SEARCH_FIELD_OWNER: &str = "";
const SEARCH_FIELD_KEY: &str = "plugin-search";
const SEARCH_FIELD_ID: &str = "vibecord-plugin-search";
const SEARCH_PLACEHOLDER: Placeholder = Placeholder {
    key: "VIBECORD_PLUGIN_SEARCH_PLACEHOLDER",
    text: "Search plugins",
};

type Make = extern "C-unwind" fn(*mut u8, *const c_void) -> *mut u8;
type MakeHeading = extern "C-unwind" fn(*mut u8, u32, *mut u8) -> *mut u8;
type Restyle = extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8;
type NewSwitch = extern "C-unwind" fn(*mut u8, *const u8, usize, bool) -> *mut u8;
type Translate =
    extern "C-unwind" fn(*mut u8, *const u8, usize, u64, *const MessageDefault) -> *mut u8;
type RichTranslate = extern "C-unwind" fn(
    *mut u8,
    *const u8,
    usize,
    u64,
    *const MessageDefault,
    *const MessageArgument,
    usize,
) -> *mut u8;
type FieldBuilder = extern "C-unwind" fn(*mut u8, *const Handle) -> *mut u8;
type FieldId = extern "C-unwind" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type Combine = extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
#[cfg(windows)]
type Background = extern "C-unwind" fn(*mut u8, *mut u8, *const Hsla) -> *mut u8;

pub(super) struct GridCell {
    pub(super) checked: bool,
    pub(super) text: &'static RowText,
}

pub(super) struct Page {
    pub(super) kit: ViewKit,
    pub(super) app: *mut c_void,
    pub(super) window: *mut c_void,
    column: Box<Scratch>,
    next: Box<Scratch>,
    switch: Box<Scratch>,
    text: Box<Scratch>,
    spare: Box<Scratch>,
    element: Box<Scratch>,
    keyed: Box<Scratch>,
    grid_rows: usize,
}

impl Page {
    pub(super) fn new(kit: ViewKit, app: *mut c_void, window: *mut c_void) -> Self {
        Self {
            kit,
            app,
            window,
            column: Scratch::new(),
            next: Scratch::new(),
            switch: Scratch::new(),
            text: Scratch::new(),
            spare: Scratch::new(),
            element: Scratch::new(),
            keyed: Scratch::new(),
            grid_rows: 0,
        }
    }

    pub(super) fn translate(&mut self, key: &'static str, text: &'static str) {
        function::<Translate>(self.kit.translate)(
            self.text.at(),
            key.as_ptr(),
            key.len(),
            message_hash(key),
            &static_default(text),
        );
    }

    pub(super) fn translate_rich(
        &mut self,
        key: &'static str,
        text: &'static str,
        links: &'static [(&'static str, &'static str)],
    ) {
        let arguments: Vec<MessageArgument> = links
            .iter()
            .map(|(name, url)| MessageArgument {
                name: name.as_ptr(),
                name_len: name.len(),
                value: [BORROWED_TEXT, url.as_ptr() as usize, url.len()],
            })
            .collect();

        let pointer = if arguments.is_empty() {
            std::ptr::NonNull::<MessageArgument>::dangling().as_ptr()
        } else {
            arguments.as_ptr()
        };

        function::<RichTranslate>(self.kit.picks.rich_translate)(
            self.text.at(),
            key.as_ptr(),
            key.len(),
            message_hash(key),
            &static_default(text),
            pointer,
            arguments.len(),
        );
    }

    pub(super) fn open_column(&mut self) {
        let picks = self.kit.picks;

        function::<Make>(picks.div)(self.next.at(), picks.location as *const c_void);
        function::<Restyle>(picks.column[0])(self.column.at(), self.next.at());
        function::<Restyle>(picks.column[1])(self.next.at(), self.column.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    pub(super) fn apply_field(&mut self, setter: usize) {
        function::<Combine>(setter)(self.spare.at(), self.switch.at(), self.text.at());

        unsafe {
            std::ptr::copy_nonoverlapping(
                self.spare.at(),
                self.switch.at(),
                self.kit.picks.field_size,
            );
        }
    }

    pub(super) fn make_row(
        &mut self,
        checked: bool,
        text: &'static RowText,
        vtable: &'static ToggleVtable,
    ) -> Box<Scratch> {
        let picks = self.kit.picks;

        function::<NewSwitch>(picks.switch)(
            self.switch.at(),
            text.switch_id.as_ptr(),
            text.switch_id.len(),
            checked,
        );

        self.translate(text.name_key, text.name);
        self.apply_field(picks.label);

        self.translate_rich(text.description_key, text.description, text.links);
        self.apply_field(picks.description);

        unsafe {
            let slot = self.switch.at().add(self.kit.click_slot).cast::<usize>();

            slot.write_unaligned(text.handler);
            slot.add(1)
                .write_unaligned(vtable as *const ToggleVtable as usize);
        }

        let mut element = Scratch::new();

        function::<Restyle>(picks.row_element)(element.at(), self.switch.at());

        element
    }

    pub(super) fn append(&mut self, element: &mut Scratch) {
        function::<Combine>(self.kit.picks.child)(self.next.at(), self.column.at(), element.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    pub(super) fn append_div(&mut self, div: &mut Scratch) {
        let mut element = Scratch::new();

        function::<Restyle>(self.kit.into_any)(element.at(), div.at());
        self.append(&mut element);
    }

    pub(super) fn add_row(
        &mut self,
        checked: bool,
        text: &'static RowText,
        vtable: &'static ToggleVtable,
    ) {
        let mut element = self.make_row(checked, text, vtable);

        let Some(flex) = self.kit.flex else {
            self.append(&mut element);
            return;
        };

        let mut div = self.empty_div();
        let mut padded = Scratch::new();

        function::<Restyle>(flex.gutter)(padded.at(), div.at());
        flex.padding.write_rems(padded.at(), ROW_PADDING);
        function::<Combine>(self.kit.picks.child)(div.at(), padded.at(), element.at());
        self.append_div(&mut div);
    }

    pub(super) fn empty_div(&mut self) -> Box<Scratch> {
        let picks = self.kit.picks;
        let mut element = Scratch::new();

        function::<Make>(picks.div)(element.at(), picks.location as *const c_void);

        element
    }

    pub(super) fn add_grid_row(
        &mut self,
        heading: Option<Heading>,
        flex: CellSetters,
        into_element: usize,
        cells: &[GridCell],
    ) {
        if self.grid_rows != 0
            && let Some(heading) = heading
        {
            self.add_heading(heading, CARD_ROW_GAP);
        }
        self.grid_rows += 1;

        let picks = self.kit.picks;

        let mut spare = self.empty_div();
        let mut row = Scratch::new();

        function::<Restyle>(picks.column[0])(row.at(), spare.at());

        for (index, padding) in GRID_CELL_PADDING.into_iter().enumerate() {
            if index != 0
                && let Some(heading) = heading
            {
                self.append_heading_to(heading, *CARD_GAP, &mut row, spare.as_mut());
            }

            let mut cell = self.empty_div();

            function::<Restyle>(flex.overflow_hidden)(spare.at(), cell.at());
            function::<Restyle>(flex.full_width)(cell.at(), spare.at());
            function::<Restyle>(flex.gutter)(spare.at(), cell.at());
            std::mem::swap(&mut cell, &mut spare);
            #[cfg(not(windows))]
            flex.padding.write_rems(cell.at(), padding);

            #[cfg(windows)]
            {
                let _ = padding;
                if let Some(background) = flex.background {
                    function::<Background>(background)(spare.at(), cell.at(), &CARD_BACKGROUND);
                    std::mem::swap(&mut cell, &mut spare);
                }
            }

            if let Some(shown) = cells.get(index) {
                let mut element = self.make_row(shown.checked, shown.text, toggle_vtable());

                function::<Combine>(picks.child)(spare.at(), cell.at(), element.at());
                std::mem::swap(&mut cell, &mut spare);
            }

            function::<Restyle>(into_element)(self.keyed.at(), cell.at());
            function::<Combine>(picks.child)(spare.at(), row.at(), self.keyed.at());
            std::mem::swap(&mut row, &mut spare);
        }

        self.append_div(&mut row);
    }

    fn append_heading_to(
        &mut self,
        heading: Heading,
        (key, text): HeadingText,
        parent: &mut Scratch,
        spare: &mut Scratch,
    ) {
        self.translate(key, text);
        self.make_heading(heading.make);
        function::<Combine>(heading.append)(spare.at(), parent.at(), self.element.at());
        std::mem::swap(parent, spare);
    }

    pub(super) fn add_heading_with_back(&mut self, heading: Heading, text: &str) {
        let Some(flex) = self.kit.flex else {
            self.add_heading(heading, text);
            return;
        };

        let mut button = Scratch::new();

        if !silent_typing_button::back_button(button.at()) {
            self.add_heading(heading, text);
            return;
        }

        let picks = self.kit.picks;
        let (key, text) = heading_text(text);

        let mut first = self.empty_div();
        let mut second = Scratch::new();
        let mut wrapped = Scratch::new();

        function::<Restyle>(flex.gutter)(second.at(), first.at());
        flex.padding
            .write_rems(second.at(), [0.0, BACK_GAP_REMS, 0.0, 0.0]);
        function::<Combine>(picks.child)(first.at(), second.at(), button.at());
        function::<Restyle>(self.kit.into_any)(wrapped.at(), first.at());

        let mut row = self.empty_div();

        function::<Restyle>(picks.column[0])(second.at(), row.at());
        function::<Combine>(picks.child)(row.at(), second.at(), wrapped.at());

        self.translate(key, text);
        self.make_heading(heading.make);
        function::<Combine>(heading.append)(second.at(), row.at(), self.element.at());

        self.append_div(&mut second);
    }

    fn make_heading(&mut self, make: HeadingMake) {
        match make {
            HeadingMake::Text(make) => {
                function::<Restyle>(make)(self.element.at(), self.text.at());
            }

            HeadingMake::Variant {
                function: make,
                variant,
            } => {
                function::<MakeHeading>(make)(self.element.at(), variant, self.text.at());
            }
        }
    }

    pub(super) fn add_heading(&mut self, heading: Heading, text: &str) {
        let (key, text) = heading_text(text);

        self.translate(key, text);
        self.make_heading(heading.make);
        function::<Combine>(heading.append)(self.next.at(), self.column.at(), self.element.at());
        std::mem::swap(&mut self.column, &mut self.next);
    }

    pub(super) fn add_spaced_heading(&mut self, text: &str) {
        let Some(heading) = self.kit.heading else {
            return;
        };

        self.add_heading(heading, SECTION_SPACER);
        self.add_heading(heading, text);
    }

    pub(super) fn add_search_field(&mut self, field: Option<(TextFieldKit, &Handle)>) {
        if let Some((fields, handle)) = field {
            self.add_field(fields, SEARCH_FIELD_ID, handle, SEARCH_FIELD_PADDING);
        }
    }

    pub(super) fn plugin_search(&mut self) -> Option<(TextFieldKit, Handle, String)> {
        let fields = self.kit.text_field?;
        let handle = text_field::field(
            &fields,
            SEARCH_FIELD_OWNER,
            SEARCH_FIELD_KEY,
            SEARCH_PLACEHOLDER,
            self.app,
            self.window,
        );

        let typed = text_field::read(&fields.reader, self.app, &handle).unwrap_or_default();

        Some((fields, handle, typed))
    }

    pub(super) fn add_field(
        &mut self,
        fields: TextFieldKit,
        id: &'static str,
        handle: &Handle,
        padding: [f32; 4],
    ) {
        let mut builder = Scratch::new();
        let mut holder = Scratch::new();

        let mut div = self.empty_div();

        if let Some(flex) = self.kit.flex {
            let mut padded = Scratch::new();

            function::<Restyle>(flex.gutter)(padded.at(), div.at());
            flex.padding.write_rems(padded.at(), padding);
            div = padded;
        }

        match fields.field {
            FieldKind::Plain(plain) => {
                function::<FieldBuilder>(plain.new)(builder.at(), handle);
                function::<Combine>(plain.child)(holder.at(), div.at(), builder.at());
            }

            FieldKind::Search(search) => {
                let mut named = Scratch::new();

                function::<FieldBuilder>(search.builder)(builder.at(), handle);
                function::<FieldId>(search.with_id)(
                    named.at(),
                    builder.at(),
                    id.as_ptr(),
                    id.len(),
                );

                unsafe { named.at().add(search.flag_at).write(1) };

                function::<Combine>(search.child)(holder.at(), div.at(), named.at());
            }
        }

        function::<Restyle>(fields.element)(self.keyed.at(), holder.at());
        function::<Combine>(self.kit.picks.child)(
            self.next.at(),
            self.column.at(),
            self.keyed.at(),
        );
        std::mem::swap(&mut self.column, &mut self.next);
    }

    pub(super) fn finish(mut self, out: *mut u8) {
        function::<Restyle>(self.kit.into_any)(out, self.column.at());
    }
}
