//! Safe Chat Links (`mc_mods::mods::safe_chat_links`), the client half: the grey line the tooltip
//! of a link in chat or in a book gets, saying exactly what a click on it does.
//!
//! The line follows the same rules as the click itself, so it never claims more than the click
//! would do:
//! * a web link (`open_url`): `Opens <address>`, only when the click would open it (Chat Links
//!   on and an http or https address the click's check lets through);
//! * a command (`run_command`): what the server receives, cut at the 100 characters the chat
//!   packet carries and with its spaces evened out the way the server reads it. Starting with
//!   `/` it is a command (`Runs /...`), otherwise a chat message everyone sees
//!   (`Says in chat: ...`);
//! * a suggestion (`suggest_command`): `Puts in your chat box: ...`, nothing sent;
//! * in 1.7.10 every click needs Chat Links, as there (`component_clicked_v5`);
//! * nothing for a click that does nothing, and nothing for the client's own links (the
//!   screenshot line's file name and `[COPY]`).
//!
//! The server's own hover text stays first, as vanilla draws it; the line goes under it, or
//! alone when there is none. A long target wraps, the verb on its own line above it. `§` and
//! control characters show as `?`, and in a web address every character outside plain ASCII
//! shows %-encoded (as a browser sends it), so a look-alike letter cannot pass for another.
//! A book's page is the same in 1.8.9, where its clicks follow chat's rules; one in 1.7.10 is plain
//! text without links.

use mc_mods::mods::safe_chat_links::DESCRIPTOR;
use mc_protocol::play::C2SPlay;
use mc_ui::font::component::{ClickAction, ResolvedStyle};
use mc_ui::font::FontRenderer;
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::chat::{hover_content, ChatHoverContent, ChatLayout, LONG_INPUT_LENGTH};

use super::super::{allowed_external_url, Client};

/// The line's colour: vanilla's grey (`§7`), under the server's own text.
const MUTED: &str = "\u{a7}7";
/// The widest the line gets, in GUI pixels, before it wraps (and never wider than half the
/// screen).
const WRAP_WIDTH: i32 = 300;
/// The most of a target the tooltip shows; the rest is counted instead.
const MAX_TARGET_CHARS: usize = 400;

/// What a left click on a chat component does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClickPreview {
    /// Opens this web address.
    Opens(String),
    /// Sends this command (it starts with `/`) to the server.
    Runs(String),
    /// Sends this as a chat message everyone sees.
    Says(String),
    /// Puts this in the chat box; nothing is sent.
    Suggests(String),
}

/// What a left click on `style` does, by the rules the click follows: 1.8.9's
/// `ChatScreen::component_clicked`, or 1.7.10's `component_clicked_v5` (`v1_7_10`), then the
/// client's handling of the action. `input_limit` is the chat box's length in UTF-16 units.
pub(crate) fn click_preview(
    style: &ResolvedStyle,
    chat_links: bool,
    v1_7_10: bool,
    input_limit: usize,
) -> Option<ClickPreview> {
    let click = style.click_event.as_ref()?;
    if v1_7_10 && !chat_links {
        return None;
    }
    match click.action {
        ClickAction::OpenUrl => (chat_links && allowed_external_url(&click.value))
            .then(|| ClickPreview::Opens(click.value.clone())),
        ClickAction::RunCommand => {
            let sent = match crate::outbound::chat_message(&click.value) {
                C2SPlay::ChatMessage(chat) => chat.message,
                _ => click.value.clone(),
            };
            let read = server_reads(&sent);
            Some(if read.starts_with('/') {
                ClickPreview::Runs(read)
            } else {
                ClickPreview::Says(read)
            })
        }
        ClickAction::SuggestCommand => Some(ClickPreview::Suggests(utf16_prefix(
            &click.value,
            input_limit,
        ))),
        ClickAction::OpenFile
        | ClickAction::CopyImage
        | ClickAction::TwitchUserInfo
        | ClickAction::ChangePage => None,
    }
}

/// A chat message as the server reads it before deciding whether it is a command:
/// `StringUtils.normalizeSpace` (1.8.9's and 1.7.10's `processChatMessage`). Java's `trim`
/// drops every character up to U+0020 at both ends; then each space, no-break space or ASCII
/// whitespace character, with the ASCII whitespace after it, becomes one space.
fn server_reads(message: &str) -> String {
    let trimmed = message.trim_matches(|c: char| c <= ' ');
    let ascii_space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r');
    let mut out = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    while let Some(c) = chars.next() {
        if ascii_space(c) || c == '\u{a0}' {
            out.push(' ');
            while chars.next_if(|&next| ascii_space(next)).is_some() {}
        } else {
            out.push(c);
        }
    }
    out
}

/// The first `units` UTF-16 units of `text`, whole characters only (what a text field of that
/// length keeps).
fn utf16_prefix(text: &str, units: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= units
        })
        .collect()
}

/// `text` as the tooltip can show it: `§` and control characters as `?`; in a web address
/// (`url`) every character outside plain ASCII %-encoded.
fn shown(text: &str, url: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\u{a7}' || c.is_control() {
            out.push('?');
        } else if url && !c.is_ascii() {
            let mut bytes = [0; 4];
            for byte in c.encode_utf8(&mut bytes).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The tooltip lines for `preview`, wrapped at `wrap_width` GUI pixels.
pub(crate) fn preview_lines(
    preview: &ClickPreview,
    font: &FontRenderer,
    wrap_width: i32,
) -> Vec<String> {
    let (verb, target, url) = match preview {
        ClickPreview::Opens(address) => ("Opens", address, true),
        ClickPreview::Runs(command) => ("Runs", command, false),
        ClickPreview::Says(message) => ("Says in chat:", message, false),
        ClickPreview::Suggests(text) => ("Puts in your chat box:", text, false),
    };
    let total = target.chars().count();
    let mut target = shown(
        &target.chars().take(MAX_TARGET_CHARS).collect::<String>(),
        url,
    );
    let one_line = format!("{MUTED}{verb} {target}");
    if total <= MAX_TARGET_CHARS && font.string_width(&one_line) <= wrap_width {
        return vec![one_line];
    }
    // Too wide: the verb on a line of its own and the target wrapped under it.
    let heading = verb.strip_suffix(':').unwrap_or(verb);
    let mut lines = vec![format!("{MUTED}{heading}:")];
    if target.is_empty() {
        target.push(' ');
    }
    lines.extend(font.wrap_to_lines(&format!("{MUTED}{target}"), wrap_width));
    if total > MAX_TARGET_CHARS {
        lines.push(format!(
            "{MUTED}...and {} more characters",
            total - MAX_TARGET_CHARS
        ));
    }
    lines
}

/// The width the line wraps at on a screen `screen_width` GUI pixels wide.
fn wrap_width(screen_width: i32) -> i32 {
    (screen_width / 2).clamp(100, WRAP_WIDTH)
}

/// The tooltip of a component: the server's own hover text, then the lines saying what a click does.
pub(crate) fn tooltip_lines(
    hover: Option<ChatHoverContent>,
    click_lines: Vec<String>,
) -> Option<Vec<String>> {
    match hover {
        Some(ChatHoverContent::Text(mut lines) | ChatHoverContent::Achievement(mut lines)) => {
            lines.extend(click_lines);
            Some(lines)
        }
        None => (!click_lines.is_empty()).then_some(click_lines),
    }
}

/// The settings generation the switch was read at (`0` = never; the store starts at 1).
#[derive(Debug, Default)]
pub(crate) struct SafeChatLinksState {
    seen: u64,
    on: bool,
}

impl Client {
    /// `driver.rs`'s chat tooltip (chat open): the lines saying what a click on the component
    /// under the cursor does, to go under the server's own hover text. Empty with the switch off
    /// or when a click there does nothing.
    pub(crate) fn safe_chat_links_lines(
        &mut self,
        ctx: &ScreenCtx,
        layout: &ChatLayout,
    ) -> Vec<String> {
        if !self.safe_chat_links_on() {
            return Vec::new();
        }
        let (x, y) = self.cursor_window;
        let Some(style) = self
            .chat
            .style_at_window(x, y, ctx, layout, true, &self.font)
        else {
            return Vec::new();
        };
        self.click_lines(style, ctx.width)
    }

    /// The tooltip of the text of `style` in an open book: as vanilla draws it, with the lines
    /// saying what a click there does.
    pub(crate) fn book_tooltip_lines(
        &mut self,
        style: &ResolvedStyle,
        screen_width: i32,
    ) -> Option<Vec<String>> {
        if style.hover_event.is_none() && style.click_event.is_none() {
            return None;
        }
        let inventory_key_name = self
            .settings
            .keys
            .get(mc_render::input::keys::INVENTORY)
            .map(|binding| binding.binding().display_name())
            .unwrap_or_default();
        let hover = hover_content(
            style,
            self.settings.advanced_item_tooltips,
            &inventory_key_name,
            &self.font,
            &self.assets.language,
        );
        let click_lines = if self.safe_chat_links_on() {
            self.click_lines(style, screen_width)
        } else {
            Vec::new()
        };
        tooltip_lines(hover, click_lines)
    }

    /// Whether the switch is on.
    fn safe_chat_links_on(&mut self) -> bool {
        let generation = self.mods.settings.generation();
        if self.safe_chat_links.seen != generation {
            self.safe_chat_links.seen = generation;
            self.safe_chat_links.on = self.mods.settings.enabled(DESCRIPTOR.id);
        }
        self.safe_chat_links.on
    }

    /// [`Self::safe_chat_links_lines`] for an already hit-tested style.
    fn click_lines(&self, style: &ResolvedStyle, screen_width: i32) -> Vec<String> {
        let input_limit = usize::try_from(LONG_INPUT_LENGTH).unwrap_or(0);
        click_preview(
            style,
            self.settings.chat_links,
            self.plays_1_7_10(),
            input_limit,
        )
        .map(|preview| preview_lines(&preview, &self.font, wrap_width(screen_width)))
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use mc_ui::font::component::{ChatComponent, ChatStyle, ClickEvent};

    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};

    /// A client on the real assets. `None` = skip without the vanilla jar (`MC_JARS_DIR`).
    fn client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar in this checkout");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// On by default, the line under the cursor's link; Chat Links off (the click does nothing)
    /// or the switch off (vanilla): no line.
    #[test]
    fn the_line_follows_the_switch_and_what_the_click_would_do() {
        let Some((mut client, _dir)) = client() else {
            return;
        };
        let layout = ChatLayout::from_settings(&client.settings);
        let link = ChatComponent::text("w".repeat(40)).with_style(ChatStyle {
            click_event: Some(
                ClickEvent {
                    action: ClickAction::OpenUrl,
                    value: "https://example.invalid/".into(),
                }
                .into(),
            ),
            ..ChatStyle::default()
        });
        client.chat.add_message(
            link,
            0,
            client.tick as i32,
            &layout,
            &client.font,
            &client.assets.language,
            true,
        );
        let ctx = ScreenCtx::new(client.resolution(854, 480), 0.0);
        // Over the bottom chat line, in the window's bottom-up pixels.
        client.cursor_window = (20, 60);
        assert!(
            client
                .chat
                .style_at_window(20, 60, &ctx, &layout, true, &client.font)
                .is_some(),
            "the cursor is on the link"
        );
        assert_eq!(
            client.safe_chat_links_lines(&ctx, &layout),
            vec![format!("{MUTED}Opens https://example.invalid/")]
        );
        client.settings.chat_links = false;
        assert!(client.safe_chat_links_lines(&ctx, &layout).is_empty());
        client.settings.chat_links = true;
        client.mods.settings.set_built_in(DESCRIPTOR.id, false);
        assert!(client.safe_chat_links_lines(&ctx, &layout).is_empty());
    }

    /// A signed book whose page has a command under a server's own text, a link without one, and
    /// plain words: the same tooltips as in chat, none for the plain words, and vanilla's alone with
    /// the switch off.
    #[test]
    fn a_book_says_what_a_click_on_its_page_does() {
        use mc_ui::screens::book::BookScreen;
        use mc_ui::widget::draw::DrawList;

        let Some((mut client, _dir)) = client() else {
            return;
        };
        let page = r##"["",{"text":"reward\n","hoverEvent":{"action":"show_text","value":"Free!"},
            "clickEvent":{"action":"run_command","value":"/pay Someone 1000"}},
            {"text":"site\n","clickEvent":{"action":"open_url","value":"https://example.invalid/"}},
            {"text":"next\n","clickEvent":{"action":"change_page","value":"2"}},"words"]"##;
        let mut tag = mc_nbt::NbtCompound::new();
        tag.insert("title", mc_nbt::Nbt::String("Title".into()));
        tag.insert("author", mc_nbt::Nbt::String("Someone".into()));
        tag.insert(
            "pages",
            mc_nbt::Nbt::list(vec![mc_nbt::Nbt::String(page.into())]),
        );
        let book = mc_protocol::ItemStack {
            item_id: 387,
            count: 1,
            damage: 0,
            nbt: Some(tag),
        };
        let mut screen = BookScreen::new(book, "Dev", false);
        let ctx = ScreenCtx::new(client.resolution(854, 480), 0.0);
        screen.init(&ctx, &client.assets.language);
        // The page starts 36 GUI pixels into the book and 34 under the screen's top, 9 a row.
        let left = (ctx.width - 192) / 2 + 36;
        let mut at = |client: &mut Client, x: i32, row: i32| {
            screen.draw(
                &mut DrawList::new(),
                &mut client.font,
                &ctx,
                (x, 34 + 9 * row + 4),
                &client.assets.language,
            );
            let style = screen.hovered().cloned()?;
            client.book_tooltip_lines(&style, ctx.width)
        };
        let runs = format!("{MUTED}Runs /pay Someone 1000");
        let opens = format!("{MUTED}Opens https://example.invalid/");
        let shown = at(&mut client, left + 2, 0).expect("the command's tooltip");
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(shown[0].contains("Free!"), "{shown:?}");
        assert_eq!(shown[1], runs);
        assert_eq!(at(&mut client, left + 2, 1), Some(vec![opens]));
        for (x, row) in [(left + 2, 2), (left + 2, 3), (left + 100, 0), (left - 9, 0)] {
            assert_eq!(at(&mut client, x, row), None, "{x} in row {row}");
        }

        client.mods.settings.set_built_in(DESCRIPTOR.id, false);
        let shown = at(&mut client, left + 2, 0).expect("the server's own text");
        assert!(shown.len() == 1 && shown[0].contains("Free!"), "{shown:?}");
        assert_eq!(at(&mut client, left + 2, 1), None);
    }

    /// A long target goes under its verb, wrapped; past 400 characters the rest is counted.
    #[test]
    fn a_long_target_wraps_under_its_verb() {
        let Some((client, _dir)) = client() else {
            return;
        };
        let font = &client.font;
        let short = ClickPreview::Runs("/spawn".to_owned());
        assert_eq!(
            preview_lines(&short, font, 200),
            vec![format!("{MUTED}Runs /spawn")]
        );

        let address = format!("https://example.invalid/{}", "a".repeat(150));
        let lines = preview_lines(&ClickPreview::Opens(address.clone()), font, 200);
        assert_eq!(lines[0], format!("{MUTED}Opens:"));
        assert!(lines.len() > 2, "{lines:?}");
        let joined: String = lines[1..]
            .iter()
            .map(|line| line.replace(MUTED, ""))
            .collect();
        assert_eq!(joined, address, "the whole address, in order");
        assert!(lines
            .iter()
            .all(|line| font.string_width(line) <= 200 && line.starts_with(MUTED)));

        let said = ClickPreview::Says("z".repeat(450));
        let lines = preview_lines(&said, font, 200);
        assert_eq!(lines[0], format!("{MUTED}Says in chat:"));
        assert_eq!(
            lines.last().map(String::as_str),
            Some("\u{a7}7...and 50 more characters")
        );
    }

    fn style(action: ClickAction, value: &str) -> ResolvedStyle {
        ResolvedStyle {
            click_event: Some(
                ClickEvent {
                    action,
                    value: value.to_owned(),
                }
                .into(),
            ),
            ..ResolvedStyle::default()
        }
    }

    fn preview(action: ClickAction, value: &str) -> Option<ClickPreview> {
        click_preview(&style(action, value), true, false, 256)
    }

    #[test]
    fn a_web_link_says_it_opens_the_address_when_a_click_would_open_it() {
        assert_eq!(
            preview(ClickAction::OpenUrl, "https://example.invalid/page?a=1"),
            Some(ClickPreview::Opens(
                "https://example.invalid/page?a=1".to_owned()
            ))
        );
        // Chat Links off, or an address the click refuses: the click does nothing.
        let link = style(ClickAction::OpenUrl, "https://example.invalid/");
        assert_eq!(click_preview(&link, false, false, 256), None);
        assert_eq!(preview(ClickAction::OpenUrl, "file:///secret"), None);
        assert_eq!(preview(ClickAction::OpenUrl, "javascript:alert(1)"), None);
        assert_eq!(preview(ClickAction::OpenUrl, "https://bad host/"), None);
    }

    /// A command is shown the way the server reads it: cut at 100 characters, spaces evened
    /// out, and a leading space does not hide that it is a command.
    #[test]
    fn a_command_says_what_the_server_receives_and_whether_it_runs_or_is_said() {
        assert_eq!(
            preview(ClickAction::RunCommand, "/warp spawn"),
            Some(ClickPreview::Runs("/warp spawn".to_owned()))
        );
        assert_eq!(
            preview(ClickAction::RunCommand, "I like this server"),
            Some(ClickPreview::Says("I like this server".to_owned()))
        );
        assert_eq!(
            preview(ClickAction::RunCommand, " \t /pay  Someone\t 1000 "),
            Some(ClickPreview::Runs("/pay Someone 1000".to_owned()))
        );
        assert_eq!(
            preview(ClickAction::RunCommand, "\u{1}/op Someone"),
            Some(ClickPreview::Runs("/op Someone".to_owned()))
        );
        let long = format!("/say {}", "x".repeat(200));
        assert_eq!(
            preview(ClickAction::RunCommand, &long),
            Some(ClickPreview::Runs(long[..100].to_owned()))
        );
    }

    #[test]
    fn a_suggestion_says_what_lands_in_the_chat_box() {
        assert_eq!(
            preview(ClickAction::SuggestCommand, "/msg Someone "),
            Some(ClickPreview::Suggests("/msg Someone ".to_owned()))
        );
        let long = "y".repeat(300);
        assert_eq!(
            preview(ClickAction::SuggestCommand, &long),
            Some(ClickPreview::Suggests("y".repeat(256)))
        );
    }

    #[test]
    fn clicks_that_do_nothing_and_the_clients_own_links_get_no_line() {
        for action in [
            ClickAction::OpenFile,
            ClickAction::CopyImage,
            ClickAction::TwitchUserInfo,
            ClickAction::ChangePage,
        ] {
            assert_eq!(preview(action, "x"), None, "{action:?}");
        }
        assert_eq!(
            click_preview(&ResolvedStyle::default(), true, false, 256),
            None
        );
    }

    /// 1.7.10: every click needs Chat Links; with it on, the same lines as 1.8.9.
    #[test]
    fn in_1_7_10_every_click_needs_chat_links() {
        for action in [
            ClickAction::OpenUrl,
            ClickAction::RunCommand,
            ClickAction::SuggestCommand,
        ] {
            let link = style(action, "https://example.invalid/");
            assert_eq!(click_preview(&link, false, true, 100), None, "{action:?}");
            assert_eq!(
                click_preview(&link, true, true, 100),
                click_preview(&link, true, false, 100),
                "{action:?}"
            );
        }
        // In 1.8.9 a command needs no Chat Links.
        let command = style(ClickAction::RunCommand, "/spawn");
        assert!(click_preview(&command, false, false, 256).is_some());
    }

    #[test]
    fn the_server_reads_a_message_with_its_spaces_evened_out() {
        assert_eq!(server_reads("  a  b\t\tc \u{a0}d  "), "a b c  d");
        assert_eq!(server_reads("\u{a0}x"), " x");
        assert_eq!(server_reads(""), "");
        assert_eq!(server_reads("\u{7}\u{1f} hi"), "hi");
    }

    #[test]
    fn odd_characters_show_as_question_marks_and_look_alikes_in_addresses_as_escapes() {
        assert_eq!(shown("a\u{a7}cb\u{7}", false), "a?cb?");
        assert_eq!(shown("caf\u{e9}", false), "caf\u{e9}");
        assert_eq!(
            shown("https://\u{430}pple.example/\u{200b}", true),
            "https://%D0%B0pple.example/%E2%80%8B"
        );
        assert_eq!(utf16_prefix("ab\u{1f600}c", 3), "ab");
        assert_eq!(utf16_prefix("ab\u{1f600}c", 4), "ab\u{1f600}");
    }
}
