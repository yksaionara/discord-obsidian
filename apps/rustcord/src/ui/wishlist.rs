//! The Wishlist tab of somebody's full profile: what they put on it, as
//! Discord's grid of cards.
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::style::{icon, icon_font, overlay, Theme};
use discord::commerce::{Money, ShopItem};
use discord::model::{Id, User, UserProfile};
use eframe::egui::{self, vec2, Rect, RichText, Sense, Stroke, Ui};
use serde_json::Value;
use std::sync::Arc;

/// A profile's wishlist, as far as you may see it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Wishlist<'a> {
    id: u64,
    updated: &'a str,
    public: bool,
}

/// The wishlist of profile `p`. `own`: it's yours, so a private one counts too.
pub(super) fn available(p: &UserProfile, own: bool) -> Option<Wishlist<'_>> {
    if p.private == Some(true) && !own {
        return None;
    }
    let (id, settings) = p.wishlist_settings.as_object()?.iter().next()?;
    let public = settings["visibility"] == 1;
    (own || public).then_some(Wishlist { id: id.parse().ok()?, updated: settings["updated_at"].as_str().unwrap_or_default(), public })
}

pub(super) struct Item {
    name: String,
    /// What it is (0 decoration, 1 effect, 2 nameplate…) and its picture.
    art: Option<(u8, String)>,
    price: Option<String>,
    /// Its page in Discord's shop.
    link: Option<String>,
}

/// Any other picture than a decoration's, an effect's or a nameplate's.
const PLAIN: u8 = u8::MAX;

fn price(data: &Value, item: &Value) -> Option<String> {
    let pricing = &data["storefront_pricing"];
    let key = &pricing["sku_price_map"][item["sku_id"].as_str()?]["pricing_result_id"];
    let id = key.as_str().map(str::to_owned).or_else(|| key.as_u64().map(|v| v.to_string()))?;
    let result = &pricing["pricing_result_id_map"][id.as_str()];
    money(&result["1"]["user_price"]).or_else(|| money(&result["0"]["user_price"]))
}

fn money(prices: &Value) -> Option<String> {
    let v = prices.as_array()?.iter().find(|p| p["currency"].as_str().is_some_and(|c| c != "discord_orb") && p["amount"].is_u64())?;
    let mut m: Money = serde_json::from_value(v.clone()).ok()?;
    if v["exponent"].is_null() {
        m.exponent = match m.currency.to_ascii_lowercase().as_str() {
            "jpy" | "krw" | "vnd" | "clp" => 0,
            "bhd" | "kwd" | "omr" => 3,
            _ => 2,
        };
    }
    Some(m.display())
}

/// What's still wished for: things somebody has by now drop off the list.
fn items(data: &Value) -> Vec<Item> {
    let open = data["wishlist_items"].as_array().into_iter().flatten().filter(|v| v["is_owned"] != true);
    open.filter_map(|v| {
        let sku = &v["sku"];
        let name = v["sku_name"].as_str().or_else(|| sku["name"].as_str())?.to_owned();
        let art = |v: &Value| {
            let item: ShopItem = serde_json::from_value(v.clone()).ok()?;
            Some((item.kind, item.preview()?))
        };
        let shop = art(&v["collectibles_item"]).or_else(|| v["bundle_items"].as_array()?.iter().find_map(art));
        let link = shop.is_some().then(|| v["sku_id"].as_str()).flatten().map(|sku| format!("https://discord.com/shop#itemSkuId={sku}"));
        let art = shop.or_else(|| {
            let app = sku["application_id"].as_str()?.parse::<u64>().ok()?;
            let asset = sku["thumbnail"]["id"].as_str()?.parse::<u64>().ok()?;
            Some((PLAIN, format!("https://cdn.discordapp.com/app-assets/{app}/{asset}.png?size=256")))
        });
        let price = price(data, v).or_else(|| money(&sku["prices"]["0"]["country_prices"]["prices"]));
        Some(Item { name, art, price, link })
    })
    .collect()
}

/// Cards per row and how wide each is: 133 px at least, 8 px apart.
fn columns(w: f32) -> (usize, f32) {
    let n = (((w + 8.0) / (133.0 + 8.0)).floor() as usize).max(1);
    (n, (w - 8.0 * (n - 1) as f32) / n as f32)
}

impl RustCord {
    /// What's on `owner`'s wishlist. Asked for as their full profile opens,
    /// and again once it changed.
    pub(super) fn wishlist(&mut self, of: Wishlist, owner: Id) -> Option<Arc<Vec<Item>>> {
        let tag = format!("wishlist:{owner}:{}:{}", of.id, of.updated);
        self.api_get_once(&tag, format!("/wishlists/{}?source=user_profile", of.id));
        let data = self.api_result(&tag)?.as_ref().ok()?;
        let key = egui::Id::new((&tag, self.store.me_id()));
        let list = self.ctx.data_mut(|d| d.get_temp_mut_or_insert_with(key, || Arc::new(items(data))).clone());
        (!list.is_empty()).then_some(list)
    }

    /// One that couldn't be loaded is asked for again with the next profile opened.
    pub(super) fn forget_failed_wishlists(&mut self) {
        self.api_results.retain(|tag, answer| answer.is_ok() || !tag.starts_with("wishlist:"));
    }
}

/// The tab: how many there are, then a card each, worn by `owner`.
pub(super) fn tab(ui: &mut Ui, t: &Theme, of: Wishlist, list: &[Item], owner: &User) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let small = |text: String| RichText::new(text).font(crate::style::medium(12.0)).color(super::profile::subtle(t));
    if !of.public {
        ui.label(small(tr("Your Wishlist is private - only you can see it.").into()));
        ui.add_space(8.0);
    }
    ui.label(small(if list.len() == 1 { tr("1 Item").into() } else { trf("{count} Items", &[("count", &list.len())]) }));
    ui.add_space(12.0);
    let (n, w) = columns(ui.available_width());
    for row in list.chunks(n) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for item in row {
                let (r, resp) = ui.allocate_exact_size(vec2(w, w), Sense::click());
                if ui.is_rect_visible(r) {
                    let hovered = resp.hovered();
                    ui.painter().rect(r, 8.0, overlay(if hovered { 0.16 } else { 0.1 }), Stroke::new(1.0_f32, overlay(if hovered { 0.24 } else { 0.1 })));
                    art(ui, t, r.shrink(8.0), item, owner);
                }
                let resp = resp.on_hover_ui(|ui| {
                    ui.label(RichText::new(&item.name).font(crate::style::medium(14.0)).color(t.header_primary));
                    if let Some(price) = &item.price {
                        ui.label(RichText::new(price).size(12.0).color(t.text_muted));
                    }
                });
                if let Some(link) = &item.link {
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(link));
                    }
                }
            }
        });
        ui.add_space(8.0);
    }
}

fn art(ui: &Ui, t: &Theme, r: Rect, item: &Item, owner: &User) {
    match &item.art {
        Some((PLAIN, url)) => super::paint_contained(ui, r, egui::Image::new(url.as_str()).show_loading_spinner(false)),
        Some((kind, url)) => super::store::item_art(ui, r, *kind, url, owner),
        None => {
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, icon::SHOP, icon_font(28.0), t.interactive_muted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn private_lists_are_for_their_owner_only() {
        let with = |visibility: i32| -> UserProfile { serde_json::from_value(json!({ "wishlist_settings": { "42": { "visibility": visibility } } })).unwrap() };
        assert_eq!(available(&with(0), false), None);
        assert_eq!(available(&with(0), true), Some(Wishlist { id: 42, updated: "", public: false }));
        assert_eq!(available(&with(1), false), Some(Wishlist { id: 42, updated: "", public: true }));
        let hidden = UserProfile { private: Some(true), ..with(1) };
        assert_eq!(available(&hidden, false), None);
        assert_eq!(available(&UserProfile::default(), true), None);
    }

    #[test]
    fn what_somebody_has_by_now_is_not_listed() {
        let list = items(&json!({
            "wishlist_items": [
                { "sku_name": "Star", "sku_id": "7", "collectibles_item": { "type": 0, "asset": "star" } },
                { "sku_name": "Hat", "is_owned": true },
                { "sku": { "name": "Skin", "application_id": "5", "thumbnail": { "id": "6" } } },
            ],
            "storefront_pricing": { "sku_price_map": { "7": { "pricing_result_id": "8" } }, "pricing_result_id_map": { "8": { "1": { "user_price": [{ "currency": "usd", "amount": 499 }] } } } },
        }));
        assert_eq!(list.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["Star", "Skin"]);
        assert_eq!(list[0].price.as_deref(), Some("$4.99"));
        assert_eq!(list[0].link.as_deref(), Some("https://discord.com/shop#itemSkuId=7"));
        assert!(list[0].art.as_ref().is_some_and(|(kind, url)| *kind == 0 && url.contains("star.png")));
        assert!(list[1].link.is_none() && list[1].art.as_ref().is_some_and(|(kind, url)| *kind == PLAIN && url.contains("/5/6.png")));
    }

    #[test]
    fn cards_fill_the_row() {
        assert_eq!(columns(415.0), (3, 133.0));
        assert_eq!(columns(100.0).0, 1);
    }
}
