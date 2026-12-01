//! The client's 1.7.10 send sites: the hold on the packets a 1.7.10 frame's screen pass sends,
//! and the book screen's payload in its 1.7.10 form.
//!
//! A child of `app::driver` (declared there), so it reaches `Client`'s private fields. Each hook
//! is called from one line at its 1.8.9 site and does nothing on a 1.8.9 connection; the
//! session's half is `crate::session`'s `sends_v5` module, the packets `crate::outbound::v5`.
//! When a screen's events are handled (inside the tick, in both versions) is
//! `app/screen_phase.rs`'s business; on a 1.7.10 connection the packets the frame's own pass
//! still sends (its pointer half, the client's own UI) wait for the tick's screen phase too.

use mc_protocol::ItemStack;

use super::Client;
use crate::outbound::v5 as build;

impl Client {
    /// Hold the session's packets while the frame's screen pass runs on a 1.7.10 connection: the
    /// tick's screen phase sends them ([`Client::release_screen_packets_v5`]). Nothing on a 1.8.9
    /// connection, whose packets leave when they are sent.
    pub(super) fn hold_screen_packets_v5(&mut self, hold: bool) {
        if let Some(session) = &mut self.session {
            session.hold_screen_packets_v5(hold);
        }
    }

    /// Send what [`Client::hold_screen_packets_v5`] held, in order.
    pub(super) fn release_screen_packets_v5(&mut self) {
        if let Some(session) = &mut self.session {
            session.release_screen_packets_v5();
        }
    }

    /// The book `GuiScreenBook.sendBookToServer` sends and keeps in the hand, on this
    /// connection: on 1.7.10 a signed book's pages as typed
    /// ([`build::signed_book_pages_as_typed`]); otherwise `stack` as the screen built it. `None`
    /// when a page of a signed book is not in the form the screen builds: the book is not sent,
    /// since its pages would reach the server as JSON.
    pub(super) fn book_as_sent_v5(&self, channel: &str, stack: ItemStack) -> Option<ItemStack> {
        if !self.plays_1_7_10() || channel != "MC|BSign" {
            return Some(stack);
        }
        let typed = build::signed_book_pages_as_typed(&stack);
        if typed.is_none() {
            tracing::error!("not sending a signed book: a page is not a JSON string literal");
        }
        typed
    }
}

#[cfg(test)]
mod tests {
    use mc_nbt::Nbt;
    use mc_protocol::v5::{C2SPlay5, NbtBudget, PacketBufferV5};
    use mc_protocol::PacketBuffer;
    use mc_ui::screen_stack::ScreenCtx;
    use mc_ui::screens::book::BookScreen;
    use mc_version::GameVersion;

    use super::super::screen_phase::tests::{drain, joined, WINDOW};
    use super::super::Ui;
    use super::*;
    use crate::net::ToNet;

    /// Signing on the real book screen of a 1.7.10 session sends `MC|BSign` with the pages as
    /// typed, though the screen builds 1.8.9's JSON pages.
    #[test]
    fn signing_on_the_book_screen_sends_the_typed_pages() {
        let Some((mut client, _dir, _to_game, mut to_net)) = joined(GameVersion::V1_7_10) else {
            return;
        };
        let book = ItemStack {
            item_id: 386,
            count: 1,
            damage: 0,
            nbt: None,
        };
        client.show_screen(Some(Ui::Book(Box::new(BookScreen::new(book, "Dev", true)))));
        drain(&mut to_net);
        let ctx = ScreenCtx::new(client.resolution(WINDOW.0, WINDOW.1), 0.0);
        let typed = "a < b & c's \"q\" \u{e9}";
        let mods = mc_ui::widget::keys::Modifiers::default();
        let Ui::Book(screen) = &mut client.ui else {
            panic!("the book screen");
        };
        screen.init(&ctx, &client.assets.language);
        for ch in typed.chars() {
            screen.key_typed(Some(ch), 0, mods, &client.clipboard, &client.font);
        }
        assert_eq!(screen.current_page(), typed);
        // "Sign", the title, then "Sign and Close" in the same place.
        let (x, y) = (ctx.width / 2 - 50, 4 + 192 + 10);
        screen.mouse_clicked(x, y, 0, &client.font, &client.assets.language);
        assert!(screen.is_signing());
        for ch in "Notes".chars() {
            screen.key_typed(Some(ch), 0, mods, &client.clipboard, &client.font);
        }
        screen.mouse_clicked(x, y, 0, &client.font, &client.assets.language);
        client.drain_book_actions();

        let sent = drain(&mut to_net);
        let stack = sent
            .iter()
            .find_map(|message| match message {
                ToNet::SendV5(C2SPlay5::PluginMessage(message))
                    if message.channel == "MC|BSign" =>
                {
                    let mut payload = PacketBuffer::from_slice(&message.data);
                    payload
                        .read_item_v5(&mut NbtBudget::per_packet())
                        .expect("a protocol-5 slot")
                }
                _ => None,
            })
            .expect("MC|BSign");
        assert_eq!(stack.item_id, 387);
        let tag = stack.nbt.as_ref().expect("the book's tag");
        assert_eq!(
            tag.get_list("pages"),
            Some(&[Nbt::String(typed.to_owned())][..])
        );
        assert_eq!(tag.get("title"), Some(&Nbt::String("Notes".to_owned())));
    }
}
