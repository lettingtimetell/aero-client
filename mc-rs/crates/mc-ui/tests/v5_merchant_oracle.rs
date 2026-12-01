//! The villager trade oracle: the output a merchant window predicts for the stacks a player
//! offers, against what the real `InventoryMerchant` of each game version shows
//! (`resetRecipeAndSlots`, `MerchantRecipeList.canRecipeBeUsed`).
//!
//! The fixtures come from `tests/javaref/MerchantRef.java`, run by
//! `tests/javaref/generate-merchant.ps1` against the deobfuscated 1.7.10 and 1.8.9 client
//! classes:
//!
//! - one offer at a time (a wool, a cooked-fish and a coal offer, a book-and-emeralds offer, an
//!   offer for damaged wool and one for a named sword), and the offer's item at damages 0-3, at
//!   three counts, with and without a tag, in either slot, with the second item present, missing
//!   or wrong: 1.7.10 compares the item and the count only, 1.8.9 also the damage and a tag
//!   subset;
//! - lists of three offers (one starting with a used-up offer), each offer selected and an index
//!   past the list: with the first offer selected both versions take the first offer of the
//!   whole list the inputs pay for, used up or not; with a later one, that offer alone.
//!
//! Each line also records what the output shows when the list holds only the selected offer:
//! the rule of a client that tests the selected offer alone, which shows where the scan matters.
//!
//! The hand tests at the end follow a trade through the screen (the list as the server sends
//! it, page changes, a new list, the output click) and check which version's trades use an offer
//! up on the client.

use std::path::PathBuf;

use mc_nbt::Nbt;
use mc_protocol::play::s2c;
use mc_protocol::PacketBuffer;
use mc_ui::screen_stack::{Screen, ScreenCtx};
use mc_ui::screens::container::model::MerchantRecipe;
use mc_ui::screens::container::{
    container_for_open_window, v5, Container, ContainerArt, ContainerScreen, ItemStack,
};
use mc_ui::widget::{DrawList, ScaledResolution};
use mc_version::GameVersion;

struct Case {
    line: usize,
    index: usize,
    offers: Vec<MerchantRecipe>,
    slots: [Option<ItemStack>; 2],
    /// What the version's real `InventoryMerchant` shows.
    output: Option<ItemStack>,
    /// What it shows with only the selected offer in the list.
    selected_only: Option<ItemStack>,
}

fn decode_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

fn parse_stack(text: &str) -> Option<ItemStack> {
    if text == "-" {
        return None;
    }
    let mut parts = text.split(',');
    let item_id = parts.next().unwrap().parse().unwrap();
    let count = parts.next().unwrap().parse().unwrap();
    let damage = parts.next().unwrap().parse().unwrap();
    let nbt =
        parts.next().map(
            |hex| match mc_nbt::from_slice(&decode_hex(hex)).expect("an NBT tag").1 {
                Nbt::Compound(compound) => compound,
                other => panic!("a compound tag, got {other:?}"),
            },
        );
    Some(ItemStack {
        item_id,
        count,
        damage,
        nbt,
    })
}

fn parse_offer(text: &str) -> MerchantRecipe {
    let fields: Vec<&str> = text.split(' ').collect();
    assert_eq!(fields.len(), 4, "{text}");
    MerchantRecipe {
        buy_a: parse_stack(fields[0]).expect("an offer buys something"),
        buy_b: parse_stack(fields[1]),
        sell: parse_stack(fields[2]).expect("an offer sells something"),
        uses: fields[3].parse().unwrap(),
        max_uses: 7,
        disabled: false,
    }
}

fn read_cases(name: &str) -> Vec<Case> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/merchant")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            let parts: Vec<&str> = line.splitn(3, " ; ").collect();
            let (slots, outputs) = parts[2].split_once(" => ").expect("slots => output");
            let (output, selected_only) = outputs.split_once(" ~ ").expect("output ~ selected");
            let slots: Vec<&str> = slots.split(' ').collect();
            Case {
                line: index + 1,
                index: parts[0].parse().unwrap(),
                offers: parts[1].split(" | ").map(parse_offer).collect(),
                slots: [parse_stack(slots[0]), parse_stack(slots[1])],
                output: parse_stack(output),
                selected_only: parse_stack(selected_only),
            }
        })
        .collect()
}

/// A villager window of `version`, as a session of that version opens one.
fn villager(version: GameVersion) -> Container {
    let packet = s2c::OpenWindow {
        window_id: 4,
        inventory_type: "minecraft:villager".to_owned(),
        window_title: r#"{"text":"Villager"}"#.to_owned(),
        slot_count: 3,
        entity_id: None,
    };
    match version {
        GameVersion::V1_7_10 => v5::container_for_open_window_v5(&packet),
        GameVersion::V1_8_9 => container_for_open_window(&packet),
    }
    .expect("a villager window")
}

/// The output slot once the window holds the case's offers as the screen hands them over (the
/// whole list and the selected index), then the two inputs.
fn predict(version: GameVersion, case: &Case) -> Option<ItemStack> {
    let mut window = villager(version);
    window.set_merchant_offers(&case.offers, case.index);
    window.set_slot_contents(0, case.slots[0].clone());
    window.set_slot_contents(1, case.slots[1].clone());
    window.slot_stack(2).cloned()
}

fn describe(case: &Case, got: &Option<ItemStack>, want: &Option<ItemStack>) -> String {
    format!(
        "line {}: index {} offers {:?} slots {:?}: java {want:?}, rust {got:?}",
        case.line, case.index, case.offers, case.slots
    )
}

/// Every case of the fixture `name` where a window of `version` shows something else than Java.
fn mismatches(version: GameVersion, name: &str) -> Vec<String> {
    let cases = read_cases(name);
    assert!(cases.len() > 600, "{name}");
    cases
        .iter()
        .filter_map(|case| {
            let got = predict(version, case);
            (got != case.output).then(|| describe(case, &got, &case.output))
        })
        .collect()
}

fn assert_no_mismatches(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "{} mismatches:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(10)].join("\n")
    );
}

#[test]
fn every_1_7_10_trade_shows_what_the_1_7_10_merchant_shows() {
    assert_no_mismatches(&mismatches(GameVersion::V1_7_10, "merchant_1_7_10.txt"));
}

/// java18 `InventoryMerchant.resetRecipeAndSlots` (`:198-249`) with
/// `MerchantRecipeList.canRecipeBeUsed` (`:25-46`), the first-page scan included.
#[test]
fn every_1_8_9_trade_shows_what_the_1_8_9_merchant_shows() {
    assert_no_mismatches(&mismatches(GameVersion::V1_8_9, "merchant_1_8_9.txt"));
}

/// `MerchantRecipeList.canRecipeBeUsed` (java17 `:28-41`, java18 `:34-45`): with the first offer
/// selected, coal on the first page buys the second offer's diamond; a used-up first offer that
/// the inputs pay for hides the next one that would take them. Testing the selected offer alone
/// differs from that only there.
#[test]
fn the_first_page_trades_any_offer_in_both_versions() {
    for name in ["merchant_1_7_10.txt", "merchant_1_8_9.txt"] {
        let cases = read_cases(name);
        let scanned: Vec<&Case> = cases
            .iter()
            .filter(|case| case.output != case.selected_only)
            .collect();
        assert!(scanned.len() >= 10, "{name}: {} cases", scanned.len());
        assert!(scanned.iter().all(|case| {
            case.offers.len() > 1 && (case.index == 0 || case.index >= case.offers.len())
        }));
        let diamond_for_coal = scanned.iter().any(|case| {
            case.index == 0
                && case.slots[0].as_ref().is_some_and(|s| s.item_id == 263)
                && case.output.as_ref().is_some_and(|s| s.item_id == 264)
        });
        assert!(diamond_for_coal, "{name}");
        let hidden = cases.iter().any(|case| {
            case.index == 0
                && case.offers[0].uses == 7
                && case.slots[0]
                    .as_ref()
                    .is_some_and(|s| s.item_id == 35 && s.count >= 16)
                && case.output.is_none()
        });
        assert!(
            hidden,
            "{name}: a used-up first offer hides the second wool offer"
        );
    }
}

/// The negative control: with 1.8.9's matching rule, other wool colours and tagged stacks find
/// no trade that 1.7.10 makes.
#[test]
fn the_1_8_9_rule_refuses_trades_1_7_10_makes() {
    let cases = read_cases("merchant_1_7_10.txt");
    let differing = cases
        .iter()
        .filter(|case| case.offers.len() == 1)
        .filter(|case| predict(GameVersion::V1_8_9, case) != case.output)
        .count();
    assert!(differing > 100, "only {differing} differ");
    let orange_wool = cases
        .iter()
        .find(|case| {
            case.offers.len() == 1
                && case.offers[0].buy_a.item_id == 35
                && case.offers[0].buy_a.damage == 0
                && case.slots[0]
                    .as_ref()
                    .is_some_and(|s| s.damage == 1 && s.count >= 16)
                && case.slots[1].is_none()
        })
        .expect("orange wool for the white-wool offer");
    assert!(predict(GameVersion::V1_7_10, orange_wool).is_some());
    assert!(predict(GameVersion::V1_8_9, orange_wool).is_none());
}

fn item(item_id: i16, count: i32) -> ItemStack {
    ItemStack {
        item_id,
        count,
        damage: 0,
        nbt: None,
    }
}

fn offer(buy_a: ItemStack, buy_b: Option<ItemStack>, sell: ItemStack) -> MerchantRecipe {
    MerchantRecipe {
        buy_a,
        buy_b,
        sell,
        uses: 0,
        max_uses: 7,
        disabled: false,
    }
}

/// Wool for an emerald, coal for a diamond, a book and five emeralds for an enchanted book.
fn three_offers() -> Vec<MerchantRecipe> {
    vec![
        offer(item(35, 16), None, item(388, 1)),
        offer(item(263, 18), None, item(264, 1)),
        offer(item(340, 1), Some(item(388, 5)), item(403, 1)),
    ]
}

/// The `MC|TrList` payload a session hands the screen for window 4 (the 1.8.9 layout, which a
/// 1.7.10 session's list is lowered to).
fn offer_list(offers: &[MerchantRecipe]) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_i32(4);
    buf.write_u8(u8::try_from(offers.len()).unwrap());
    for offer in offers {
        ItemStack::write(Some(&offer.buy_a), &mut buf);
        ItemStack::write(Some(&offer.sell), &mut buf);
        buf.write_bool(offer.buy_b.is_some());
        if let Some(second) = &offer.buy_b {
            ItemStack::write(Some(second), &mut buf);
        }
        buf.write_bool(offer.disabled);
        buf.write_i32(offer.uses);
        buf.write_i32(offer.max_uses);
    }
    buf.as_slice().to_vec()
}

/// A villager screen of `version` holding [`three_offers`], as the session opens it.
fn villager_screen(version: GameVersion) -> ContainerScreen {
    villager_screen_with(version, &three_offers())
}

/// A villager screen of `version` holding `offers`, as the session opens it.
fn villager_screen_with(version: GameVersion, offers: &[MerchantRecipe]) -> ContainerScreen {
    let packet = s2c::OpenWindow {
        window_id: 4,
        inventory_type: "minecraft:villager".to_owned(),
        window_title: r#"{"text":"Villager"}"#.to_owned(),
        slot_count: 3,
        entity_id: None,
    };
    let mut screen = match version {
        GameVersion::V1_7_10 => ContainerScreen::for_open_window_v5(&packet, "Villager"),
        GameVersion::V1_8_9 => ContainerScreen::for_open_window(&packet, "Villager"),
    }
    .expect("a villager screen");
    assert!(screen
        .apply_merchant_plugin(&offer_list(offers))
        .expect("an offer list"));
    screen
}

/// `MerchantRecipeList.canRecipeBeUsed` through the screen, in both versions: on the first page
/// coal shows the second offer's diamond and the output click carries it; on the third page the
/// third offer alone is tested and coal shows nothing; on the second, the diamond again.
#[test]
fn a_first_page_trades_the_later_offer_the_inputs_pay_for() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let mut screen = villager_screen(version);
        screen.container.set_slot_contents(0, Some(item(263, 18)));
        assert_eq!(
            screen.container.slot_stack(2),
            Some(&item(264, 1)),
            "{version}"
        );
        assert!(screen.select_merchant_recipe(2));
        assert_eq!(screen.container.slot_stack(2), None, "{version}");
        assert!(screen.select_merchant_recipe(1));
        assert_eq!(
            screen.container.slot_stack(2),
            Some(&item(264, 1)),
            "{version}"
        );
        assert!(screen.select_merchant_recipe(0));
        assert_eq!(
            screen.container.slot_click(2, 0, 0, false),
            Some(item(264, 1)),
            "{version}: the click's clicked_item"
        );
        assert_eq!(screen.container.cursor(), Some(&item(264, 1)));
        assert_eq!(
            screen.container.slot_stack(0),
            None,
            "{version}: the coal paid"
        );
        assert_eq!(screen.container.slot_stack(2), None, "{version}");
    }
}

/// java17's client merchant ignores `useRecipe` (`entity/NpcMerchant.java:39`): a 1.7.10 trade
/// never uses an offer up on the client, only the server's next list does. The 1.8.9 control
/// (java18 `NpcMerchant.useRecipe` calls `incrementToolUses`) loses the offer after its last use.
#[test]
fn a_1_7_10_trade_never_uses_an_offer_up_on_the_client() {
    let wool = offer(item(35, 16), None, item(388, 1));
    let wool = MerchantRecipe {
        max_uses: 2,
        ..wool
    };
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let mut window = villager(version);
        window.set_merchant_offers(std::slice::from_ref(&wool), 0);
        for _ in 0..2 {
            window.set_slot_contents(0, Some(item(35, 16)));
            assert_eq!(window.slot_click(2, 0, 0, false), Some(item(388, 1)));
        }
        assert_eq!(window.cursor(), Some(&item(388, 2)));
        window.set_slot_contents(0, Some(item(35, 16)));
        let after = window.slot_stack(2).cloned();
        match version {
            GameVersion::V1_7_10 => assert_eq!(after, Some(item(388, 1)), "{version:?}"),
            GameVersion::V1_8_9 => assert_eq!(after, None, "{version:?}"),
        }
    }
}

/// The page the merchant screen shows.
fn page(screen: &ContainerScreen) -> usize {
    match &screen.art {
        ContainerArt::Merchant(merchant) => merchant.selected,
        _ => panic!("a merchant screen"),
    }
}

/// [`three_offers`] with the coal offer wanting 20 coal.
fn repriced_offers() -> Vec<MerchantRecipe> {
    let mut offers = three_offers();
    offers[1].buy_a.count = 20;
    offers
}

/// Whether the merchant panel draws `GuiMerchant`'s used-up cross (the first of its two blits,
/// at `83, 21` with the panel at the origin).
fn cross_drawn(screen: &ContainerScreen) -> bool {
    let mut list = DrawList::new();
    screen
        .art
        .draw_background(&mut list, 0, 0, &screen.container);
    list.vertices()
        .iter()
        .any(|vertex| vertex.pos == [83.0, 21.0])
}

/// java18's screen and container share each offer object (`IMerchant.getRecipes`), and a trade
/// counts on it (`NpcMerchant.useRecipe:49-52` -> `incrementToolUses`): after the offer's last
/// use the screen draws the used-up cross (`GuiMerchant.drawGuiContainerBackgroundLayer:
/// 158-165`), the count survives leaving the page and coming back, and the offer trades nothing
/// more. 1.7.10 counts no use on the client, so its screen never draws the cross for it.
#[test]
fn a_1_8_9_trade_uses_its_offer_up_on_the_screen_too() {
    let mut wool = offer(item(35, 16), None, item(388, 1));
    wool.max_uses = 2;
    let offers = [wool, offer(item(263, 18), None, item(264, 1))];
    for version in [GameVersion::V1_8_9, GameVersion::V1_7_10] {
        let mut screen = villager_screen_with(version, &offers);
        assert!(!cross_drawn(&screen), "{version}: before any trade");
        for _ in 0..2 {
            screen.container.set_slot_contents(0, Some(item(35, 16)));
            assert_eq!(
                screen.container.slot_click(2, 0, 0, false),
                Some(item(388, 1))
            );
            screen.container.set_cursor(None);
        }
        let used_up = version == GameVersion::V1_8_9;
        assert_eq!(
            cross_drawn(&screen),
            used_up,
            "{version}: after the last use"
        );
        assert!(screen.select_merchant_recipe(1));
        assert!(screen.select_merchant_recipe(0));
        assert_eq!(cross_drawn(&screen), used_up, "{version}: back on the page");
        screen.container.set_slot_contents(0, Some(item(35, 16)));
        assert_eq!(
            screen.container.slot_stack(2).is_none(),
            used_up,
            "{version}: one more trade"
        );
    }
}

/// Vanilla only stores a new `MC|TrList` (`NetHandlerPlayClient.handleCustomPayload` ->
/// `NpcMerchant.setRecipes`; java18 `:1826-1850`, java17 `:1407-1421`): the page, the output and
/// the offer the output came from stay until the next slot or page change. The server reprices
/// the coal offer to 20 while 18 coal sit on the second page: the diamond still shows and its
/// click pays the old 18; then wool on the kept page (the coal offer alone) shows nothing, and
/// 20 coal buys the diamond.
#[test]
fn an_offer_list_keeps_the_page_the_output_and_its_offer() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let mut screen = villager_screen(version);
        assert!(screen.select_merchant_recipe(1));
        assert_eq!(
            screen.take_plugin_outgoing().len(),
            1,
            "{version}: the page's MC|TrSel"
        );
        screen.container.set_slot_contents(0, Some(item(263, 18)));
        assert_eq!(screen.container.slot_stack(2), Some(&item(264, 1)));
        assert!(screen
            .apply_merchant_plugin(&offer_list(&repriced_offers()))
            .expect("an offer list"));
        assert_eq!(page(&screen), 1, "{version}");
        assert!(
            screen.take_plugin_outgoing().is_empty(),
            "{version}: no MC|TrSel"
        );
        assert_eq!(
            screen.container.slot_stack(2),
            Some(&item(264, 1)),
            "{version}: the output stays"
        );
        assert_eq!(
            screen.container.slot_click(2, 0, 0, false),
            Some(item(264, 1))
        );
        assert_eq!(
            screen.container.slot_stack(0),
            None,
            "{version}: the old 18 coal paid"
        );
        screen.container.set_slot_contents(0, Some(item(35, 16)));
        assert_eq!(
            screen.container.slot_stack(2),
            None,
            "{version}: the coal offer alone"
        );
        screen.container.set_slot_contents(0, Some(item(263, 20)));
        assert_eq!(screen.container.slot_stack(2), Some(&item(264, 1)));
    }
}

/// An empty new list keeps the page, as vanilla does: the handler only stores the list, and both
/// versions' screens skip drawing an empty one (java18 `GuiMerchant`
/// `drawGuiContainerBackgroundLayer:147`, `drawScreen:177`; java17 `:115`, `:136`). The previous
/// arrow stays enabled (`updateScreen`, java18 `:90-91`) and steps back one page with its
/// `MC|TrSel` (`actionPerformed:114-132`); the next arrow has nothing to go to.
#[test]
fn an_empty_offer_list_keeps_the_page() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let mut screen = villager_screen(version);
        screen.init(&ScreenCtx::new(
            ScaledResolution::new(854, 480, 1, false),
            0.0,
        ));
        assert!(screen.select_merchant_recipe(2));
        screen.take_plugin_outgoing();
        assert!(screen
            .apply_merchant_plugin(&offer_list(&[]))
            .expect("an empty list"));
        assert_eq!(page(&screen), 2, "{version}: the page stays");
        assert!(screen.container.merchant_offers().is_empty());
        assert!(!cross_drawn(&screen), "{version}: no offer to draw");

        let (left, top) = (screen.gui_left(), screen.gui_top());
        screen.mouse_clicked(left + 20, top + 30, 0);
        assert_eq!(page(&screen), 1, "{version}: the previous arrow");
        let sent = screen.take_plugin_outgoing();
        assert_eq!(sent.len(), 1, "{version}");
        assert_eq!(sent[0].data, 1_i32.to_be_bytes().to_vec());

        screen.mouse_clicked(left + 150, top + 30, 0);
        assert_eq!(page(&screen), 1, "{version}: the next arrow is off");
        assert!(screen.take_plugin_outgoing().is_empty());
    }
}

/// A page past a shorter (non-empty) new list becomes the first: vanilla keeps that index and its
/// screen would throw reading it from the list (java18 `GuiMerchant.drawScreen:181-182`, java17
/// `drawGuiContainerBackgroundLayer:117-118`), and the first page matches the same offers as
/// that index, the whole list (`MerchantRecipeList.canRecipeBeUsed`, java18 `:27`, java17 `:23`).
#[test]
fn a_page_past_a_shorter_list_becomes_the_first() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let mut screen = villager_screen(version);
        assert!(screen.select_merchant_recipe(2));
        assert!(screen
            .apply_merchant_plugin(&offer_list(&three_offers()[..2]))
            .expect("an offer list"));
        assert_eq!(page(&screen), 0, "{version}");
        screen.container.set_slot_contents(0, Some(item(263, 18)));
        assert_eq!(
            screen.container.slot_stack(2),
            Some(&item(264, 1)),
            "{version}"
        );
    }
}

// ---- trade scripts against the real client merchant of each version ----
//
// `tests/fixtures/merchant/merchant_trades_*.txt` come from `tests/javaref/MerchantTradesRef.java`
// (also run by `generate-merchant.ps1`): the real `NpcMerchant` and `ContainerMerchant` driven
// through scripts, one line per step: `scenario, action, output, cursor, slot 0, slot 1, uses`.

/// One step of a trade script and the state Java's window was left in.
struct Step {
    line: usize,
    scenario: String,
    action: String,
    /// The output slot, the cursor a `take` left, and the two inputs.
    stacks: [Option<ItemStack>; 4],
    /// Each offer's uses in the merchant's list.
    uses: Vec<i32>,
}

fn read_steps(name: &str) -> Vec<Step> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/merchant")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 7, "line {}", index + 1);
            Step {
                line: index + 1,
                scenario: fields[0].to_owned(),
                action: fields[1].to_owned(),
                stacks: [2, 3, 4, 5].map(|field| parse_stack(fields[field])),
                uses: fields[6].split(',').map(|n| n.parse().unwrap()).collect(),
            }
        })
        .collect()
}

/// The offers of a `list` action, `buyA buyB sell uses maxUses` each; an offer with all its uses
/// is sent disabled, as a server's list marks it (`MerchantRecipeList.writeToBuf`).
fn parse_list(text: &str) -> Vec<MerchantRecipe> {
    text.split(" | ")
        .map(|offer| {
            let fields: Vec<&str> = offer.split(' ').collect();
            assert_eq!(fields.len(), 5, "{offer}");
            let uses = fields[3].parse().unwrap();
            let max_uses = fields[4].parse().unwrap();
            MerchantRecipe {
                buy_a: parse_stack(fields[0]).expect("an offer buys something"),
                buy_b: parse_stack(fields[1]),
                sell: parse_stack(fields[2]).expect("an offer sells something"),
                uses,
                max_uses,
                disabled: uses >= max_uses,
            }
        })
        .collect()
}

/// Replays every script of the fixture `name` through a merchant screen of `version` as the
/// session drives one (`MC|TrList` payloads, the page arrows, slot writes, the output click) and
/// lists every step whose state differs from Java's.
fn replay(version: GameVersion, name: &str) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut screen = None;
    let mut scenario = String::new();
    for step in read_steps(name) {
        let (verb, argument) = step
            .action
            .split_once(' ')
            .unwrap_or((step.action.as_str(), ""));
        let first = step.scenario != scenario;
        if first {
            assert_eq!(
                verb, "list",
                "line {}: a script starts with a list",
                step.line
            );
            scenario.clone_from(&step.scenario);
            screen = Some(villager_screen_with(version, &parse_list(argument)));
        }
        let screen = screen.as_mut().expect("a screen");
        let mut cursor = None;
        match verb {
            "list" if first => {}
            "list" => assert!(screen
                .apply_merchant_plugin(&offer_list(&parse_list(argument)))
                .expect("an offer list")),
            "put0" => screen.container.set_slot_contents(0, parse_stack(argument)),
            "put1" => screen.container.set_slot_contents(1, parse_stack(argument)),
            "put2" => screen.container.set_slot_contents(2, parse_stack(argument)),
            "take" | "click" => {
                let slot = if verb == "take" {
                    2
                } else {
                    argument.parse().unwrap()
                };
                screen.container.slot_click(slot, 0, 0, false);
                cursor = screen.container.cursor().cloned();
                screen.container.set_cursor(None);
            }
            "shift" => {
                screen
                    .container
                    .slot_click(argument.parse().unwrap(), 0, 1, false);
                cursor = screen.container.cursor().cloned();
                screen.container.set_cursor(None);
            }
            "swap" => {
                let (slot, key) = argument.split_once(' ').expect("a slot and a key");
                screen
                    .container
                    .slot_click(slot.parse().unwrap(), key.parse().unwrap(), 2, false);
                cursor = screen.container.cursor().cloned();
                screen.container.set_cursor(None);
            }
            "page" => assert!(screen.select_merchant_recipe(argument.parse().unwrap())),
            other => panic!("line {}: no action {other}", step.line),
        }
        let got = (
            [
                screen.container.slot_stack(2).cloned(),
                cursor,
                screen.container.slot_stack(0).cloned(),
                screen.container.slot_stack(1).cloned(),
            ],
            screen
                .container
                .merchant_offers()
                .iter()
                .map(|offer| offer.uses)
                .collect::<Vec<_>>(),
        );
        if got != (step.stacks.clone(), step.uses.clone()) {
            wrong.push(format!(
                "line {} ({}: {}): rust {got:?}, java {:?} {:?}",
                step.line, step.scenario, step.action, step.stacks, step.uses
            ));
        }
    }
    wrong
}

/// java18 `NpcMerchant.useRecipe:49-52`: a trade counts on its offer, which the window then
/// treats as used up; a new list leaves the output and its old offer (`setRecipes:44-47`) until
/// one of the window's slots changes or is clicked; a slot write resets the trade, the output
/// slot's own included (`Slot.putStack:97-101` -> `InventoryMerchant.markDirty:193-196`), so a
/// shift-click or number key on the output finds its offer in a new list before paying
/// (`ContainerMerchant.transferStackInSlot:123-137`, `Container.slotClick:416-425`).
#[test]
fn every_1_8_9_trade_script_runs_as_the_1_8_9_merchant_runs_it() {
    assert_no_mismatches(&replay(GameVersion::V1_8_9, "merchant_trades_1_8_9.txt"));
}

/// java17 `NpcMerchant.useRecipe:39` counts nothing, so no offer is used up on the client.
#[test]
fn every_1_7_10_trade_script_runs_as_the_1_7_10_merchant_runs_it() {
    assert_no_mismatches(&replay(GameVersion::V1_7_10, "merchant_trades_1_7_10.txt"));
}

/// The scripts tell the versions apart where they should, and only there: a 1.8.9 window run on
/// the 1.7.10 scripts misses steps of every script that trades an offer.
#[test]
fn the_trade_scripts_tell_the_versions_apart() {
    let wrong = replay(GameVersion::V1_8_9, "merchant_trades_1_7_10.txt");
    for scenario in [
        "use_up",
        "scan_use",
        "new_list",
        "detached_use",
        "slots",
        "hidden",
    ] {
        assert!(
            wrong
                .iter()
                .any(|line| line.contains(&format!("({scenario}: "))),
            "{scenario}"
        );
    }
}
