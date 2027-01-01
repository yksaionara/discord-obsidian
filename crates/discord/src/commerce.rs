//! Quests, the collectibles Shop and Nitro: the shapes RustCord reads from
//! `GET /quests/@me`, `GET /collectibles-shop` and
//! `GET /users/@me/billing/subscriptions` (only the fields it shows).

use crate::model::Id;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

const CDN: &str = "https://cdn.discordapp.com";

// ---- Quests -------------------------------------------------------------------

/// Where a quest is accepted and claimed from: web's Quests page on a
/// computer (`QuestContent.QUEST_HOME_DESKTOP`).
const QUEST_HOME: u8 = 11;

#[derive(Clone, Debug, Default)]
pub struct QuestList {
    pub quests: Vec<Quest>,
    /// Discord has taken Quests away from the account until then.
    pub suspended_until: Option<String>,
    /// So many quests were done that no other can be accepted until then.
    pub blocked_until: Option<String>,
}

impl QuestList {
    /// Discord's answer. A quest of a kind RustCord can't read is left out
    /// alone, not the whole list with it.
    pub fn read(mut answer: Value) -> Self {
        let until = |key: &str| answer[key].as_str().map(String::from);
        let (suspended_until, blocked_until) = (until("quest_access_suspended_until"), until("quest_enrollment_blocked_until"));
        let quests = match answer.get_mut("quests").map(Value::take) {
            Some(Value::Array(list)) => list,
            _ => Vec::new(),
        };
        let quests = quests
            .into_iter()
            .filter_map(|q| {
                let id = q["id"].as_str().unwrap_or("?").to_string();
                serde_json::from_value::<Quest>(q).map_err(|e| log::warn!("quests: {id} can't be read: {e}")).ok()
            })
            .collect();
        Self { quests, suspended_until, blocked_until }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Quest {
    pub id: Id,
    pub config: QuestConfig,
    pub user_status: Option<QuestUserStatus>,
    /// Opaque, echoed back when enrolling.
    pub traffic_metadata_sealed: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestConfig {
    pub starts_at: String,
    pub expires_at: String,
    pub application: QuestApp,
    pub assets: QuestAssets,
    pub messages: QuestMessages,
    pub task_config_v2: Option<QuestTasks>,
    pub rewards_config: QuestRewards,
    pub cta_config: Option<QuestCta>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestApp {
    pub id: Id,
    pub name: String,
    pub link: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestAssets {
    pub hero: Option<String>,
    pub logotype_dark: Option<String>,
    pub game_tile_dark: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestMessages {
    pub quest_name: String,
    pub game_title: String,
    pub game_publisher: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestTasks {
    pub tasks: HashMap<String, QuestTask>,
    pub join_operator: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestTask {
    #[serde(rename = "type")]
    pub kind: String,
    /// Seconds to play / watch.
    pub target: f64,
    /// Video quests: the clip to watch.
    pub assets: Option<QuestTaskAssets>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestTaskAssets {
    pub video: Option<QuestVideoAsset>,
    pub video_low_res: Option<QuestVideoAsset>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestVideoAsset {
    /// Path on Discord's CDN (`quests/…/…_720.mp4`).
    pub url: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestRewards {
    pub rewards: Vec<QuestReward>,
    pub rewards_expire_at: Option<String>,
    /// What an in-game reward or a code is for: 0 any, 1 Xbox, 2 PlayStation,
    /// 3 Switch, 4 PC.
    pub platforms: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestReward {
    /// See [`reward`].
    #[serde(rename = "type")]
    pub kind: u8,
    pub sku_id: Option<Id>,
    pub asset: Option<String>,
    pub messages: QuestRewardMessages,
    pub orb_quantity: Option<u64>,
    pub premium_orb_quantity: Option<u64>,
    /// A decoration: when it goes away again.
    pub expires_at: Option<String>,
    /// A code: the page it is redeemed on, `{reward_code}` standing for it.
    pub redemption_link: Option<String>,
}

/// The kinds of quest reward (web's `QuestRewardTypes`).
pub mod reward {
    pub const CODE: u8 = 1;
    pub const IN_GAME: u8 = 2;
    pub const COLLECTIBLE: u8 = 3;
    pub const ORBS: u8 = 4;
    pub const NITRO: u8 = 5;
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestRewardMessages {
    pub name: String,
    pub name_with_article: String,
    /// How a code is redeemed, by platform number.
    pub redemption_instructions_by_platform: Option<HashMap<String, String>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestCta {
    pub link: Option<String>,
    pub button_label: Option<String>,
    pub subtitle: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestUserStatus {
    pub quest_id: Id,
    pub enrolled_at: Option<String>,
    pub completed_at: Option<String>,
    pub claimed_at: Option<String>,
    pub orb_quantity_claimed: Option<u64>,
    pub progress: HashMap<String, QuestProgress>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QuestProgress {
    pub value: f64,
}

/// `https://cdn.discordapp.com/<path>` for a quest asset path.
pub fn quest_asset(path: &str) -> String {
    if path.starts_with("http") {
        path.to_string()
    } else {
        format!("{CDN}/{path}")
    }
}

/// What claiming a quest's reward gave.
#[derive(Clone, Debug, Default)]
pub struct QuestClaim {
    pub claimed_at: Option<String>,
    /// The code of a reward that is one.
    pub code: Option<String>,
}

impl QuestClaim {
    /// The answer to `claim-reward`. None: Discord gave nothing (it says why
    /// only in numbers).
    pub fn read(answer: &Value) -> Option<Self> {
        if answer["errors"].as_array().is_some_and(|e| !e.is_empty()) {
            return None;
        }
        let code = answer["entitlements"].as_array().into_iter().flatten().find_map(|e| {
            e["tenant_metadata"]["quest_rewards"]["reward"]["reward_code"]["code"].as_str().map(String::from)
        });
        Some(Self { claimed_at: answer["claimed_at"].as_str().map(String::from), code })
    }
}

impl Quest {
    /// What accepting it sends. `metadata`: the quest's sealed traffic
    /// metadata, which goes back as it came.
    pub fn enroll_body(metadata: Option<&str>) -> Value {
        json!({ "location": QUEST_HOME, "is_targeted": false, "metadata_sealed": null, "traffic_metadata_sealed": metadata })
    }

    /// What claiming its reward sends, as web fills it in.
    pub fn claim_body(&self) -> Value {
        // (An in-game item names the quest's platform; the others say "any".)
        let platform = match self.reward().map(|r| r.kind) {
            Some(reward::IN_GAME) => self.platform(),
            _ => 0,
        };
        json!({ "platform": platform, "location": QUEST_HOME, "is_targeted": false, "metadata_sealed": null, "traffic_metadata_sealed": self.traffic_metadata_sealed })
    }

    /// The platform its reward is for.
    fn platform(&self) -> u8 {
        self.config.rewards_config.platforms.as_ref().and_then(|p| p.first()).copied().unwrap_or(0)
    }

    /// How a code is redeemed, in Discord's Markdown.
    pub fn code_instructions(&self) -> Option<&str> {
        let by_platform = self.reward()?.messages.redemption_instructions_by_platform.as_ref()?;
        by_platform.get(&self.platform().to_string()).or_else(|| by_platform.values().next()).map(String::as_str)
    }

    /// Where a code is redeemed, with the code filled in.
    pub fn redeem_link(&self, code: Option<&str>) -> Option<String> {
        let link = self.reward()?.redemption_link.as_deref().filter(|l| l.starts_with("https://"))?;
        let code = code.map(crate::http::url_encode).unwrap_or_default();
        Some(link.replace("{reward_code}", &code))
    }

    /// The Orbs it gives (Nitro members get more).
    pub fn orbs(&self, nitro: bool) -> Option<u64> {
        let r = self.reward().filter(|r| r.kind == reward::ORBS)?;
        r.premium_orb_quantity.filter(|p| nitro && *p > 0).or(r.orb_quantity)
    }

    /// Its page in the browser, which is also the link to share.
    pub fn link(&self) -> String {
        format!("https://discord.com/quests/{}", self.id)
    }

    /// Nothing can be done for it any more (a finished one is still claimed
    /// for a while).
    pub fn over(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        chrono::DateTime::parse_from_rfc3339(&self.config.expires_at).is_ok_and(|e| e <= now)
    }

    pub fn hero_url(&self) -> Option<String> {
        self.config.assets.hero.as_deref().filter(|p| !p.is_empty() && *p != "PLACEHOLDER").map(quest_asset)
    }

    pub fn logo_url(&self) -> Option<String> {
        self.config.assets.logotype_dark.as_deref().filter(|p| !p.is_empty() && *p != "PLACEHOLDER").map(quest_asset)
    }

    pub fn reward(&self) -> Option<&QuestReward> {
        self.config.rewards_config.rewards.first()
    }

    /// The main task (desktop play or video first), if any.
    pub fn task(&self) -> Option<&QuestTask> {
        let tasks = &self.config.task_config_v2.as_ref()?.tasks;
        ["PLAY_ON_DESKTOP", "WATCH_VIDEO", "STREAM_ON_DESKTOP", "PLAY_ACTIVITY", "ACHIEVEMENT_IN_ACTIVITY", "WATCH_VIDEO_ON_MOBILE"]
            .iter()
            .find_map(|k| tasks.get(*k))
            .or_else(|| tasks.values().next())
    }

    /// The desktop video task and its MP4 (720p when offered).
    pub fn video(&self) -> Option<(&QuestTask, String)> {
        let task = self.config.task_config_v2.as_ref()?.tasks.get("WATCH_VIDEO")?;
        let assets = task.assets.as_ref()?;
        let v = assets.video_low_res.as_ref().or(assets.video.as_ref()).filter(|v| v.url.ends_with(".mp4"))?;
        Some((task, quest_asset(&v.url)))
    }

    /// Seconds already counted on the main task.
    pub fn progress_seconds(&self) -> f64 {
        let Some(task) = self.task() else { return 0.0 };
        self.user_status.as_ref().and_then(|s| s.progress.get(&task.kind)).map_or(0.0, |p| p.value)
    }

    pub fn is_video(&self) -> bool {
        self.task().is_some_and(|t| t.kind.starts_with("WATCH_VIDEO"))
    }

    /// Only shown on phones (no desktop task).
    pub fn mobile_only(&self) -> bool {
        self.config.task_config_v2.as_ref().is_some_and(|t| !t.tasks.is_empty() && t.tasks.keys().all(|k| k.ends_with("_ON_MOBILE")))
    }

    pub fn enrolled(&self) -> bool {
        self.user_status.as_ref().is_some_and(|s| s.enrolled_at.is_some())
    }

    pub fn completed(&self) -> bool {
        self.user_status.as_ref().is_some_and(|s| s.completed_at.is_some())
    }

    pub fn claimed(&self) -> bool {
        self.user_status.as_ref().is_some_and(|s| s.claimed_at.is_some())
    }

    /// Progress 0..=1 on the main task.
    pub fn progress(&self) -> f32 {
        let Some(task) = self.task() else { return 0.0 };
        let done = self.user_status.as_ref().and_then(|s| s.progress.get(&task.kind)).map_or(0.0, |p| p.value);
        if task.target <= 0.0 {
            return 0.0;
        }
        (done / task.target).clamp(0.0, 1.0) as f32
    }
}

// ---- Shop ---------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Shop {
    pub categories: Vec<ShopCategory>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ShopCategory {
    pub sku_id: Id,
    pub name: String,
    pub summary: String,
    pub hero_banner_url: Option<String>,
    pub hero_logo_url: Option<String>,
    pub catalog_banner_url: Option<String>,
    pub products: Vec<ShopProduct>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ShopProduct {
    pub sku_id: Id,
    pub name: String,
    pub summary: String,
    /// 0 avatar decoration, 1 profile effect, 2 nameplate, 3 profile frame,
    /// 1000 bundle.
    #[serde(rename = "type")]
    pub kind: u32,
    pub items: Vec<ShopItem>,
    /// "0" regular price, "4" with Nitro.
    pub prices: HashMap<String, ShopPrice>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ShopItem {
    #[serde(rename = "type")]
    pub kind: u8,
    pub sku_id: Id,
    pub asset: Option<String>,
    pub label: Option<String>,
    #[serde(rename = "thumbnailPreviewSrc")]
    pub thumbnail: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ShopPrice {
    pub country_prices: CountryPrices,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CountryPrices {
    pub country_code: String,
    pub prices: Vec<Money>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Money {
    pub amount: u64,
    pub currency: String,
    pub exponent: u32,
}

impl Money {
    /// "£8.99", "$7.99", "8.99 PLN".
    pub fn display(&self) -> String {
        // No currency has more than a few decimals; 18 is what fits in a u64.
        let exponent = self.exponent.min(18);
        let div = 10u64.pow(exponent);
        let num = if exponent == 0 {
            self.amount.to_string()
        } else {
            format!("{}.{:0width$}", self.amount / div, self.amount % div, width = exponent as usize)
        };
        match self.currency.to_ascii_lowercase().as_str() {
            "usd" => format!("${num}"),
            "gbp" => format!("£{num}"),
            "eur" => format!("€{num}"),
            "jpy" => format!("¥{num}"),
            "discord_orb" => format!("{num} Orbs"),
            c => format!("{num} {}", c.to_uppercase()),
        }
    }
}

impl ShopProduct {
    fn price(&self, key: &str) -> Option<&Money> {
        self.prices.get(key)?.country_prices.prices.first()
    }

    pub fn regular_price(&self) -> Option<&Money> {
        self.price("0")
    }

    pub fn nitro_price(&self) -> Option<&Money> {
        self.price("4")
    }

    /// Picture to show on the card: decoration, nameplate or effect art.
    pub fn preview(&self) -> Option<(u8, String)> {
        self.items.iter().find_map(|i| i.preview().map(|u| (i.kind, u)))
    }
}

impl ShopItem {
    pub fn preview(&self) -> Option<String> {
        match self.kind {
            0 => self.asset.as_ref().map(|a| format!("{CDN}/avatar-decoration-presets/{a}.png?size=160&passthrough=false")),
            1 => self.thumbnail.clone(),
            2 => self.asset.as_ref().map(|a| {
                let a = if a.ends_with('/') { a.clone() } else { format!("{a}/") };
                format!("{CDN}/assets/collectibles/{a}static.png")
            }),
            _ => None,
        }
    }
}

// ---- Nitro --------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Subscription {
    pub id: Id,
    /// 1 Nitro (premium).
    #[serde(rename = "type")]
    pub kind: u8,
    /// 1 active, 2 past due, 3 canceled, 4 ended, 5 inactive, 6 account hold.
    pub status: u8,
    pub current_period_start: Option<String>,
    pub current_period_end: Option<String>,
    pub canceled_at: Option<String>,
    pub created_at: Option<String>,
    pub items: Vec<SubscriptionItem>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SubscriptionItem {
    pub plan_id: Id,
    pub quantity: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_formats_like_discord() {
        let m = Money { amount: 899, currency: "gbp".into(), exponent: 2 };
        assert_eq!(m.display(), "£8.99");
        let m = Money { amount: 3099, currency: "usd".into(), exponent: 2 };
        assert_eq!(m.display(), "$30.99");
        let m = Money { amount: 905, currency: "pln".into(), exponent: 2 };
        assert_eq!(m.display(), "9.05 PLN");
    }

    #[test]
    fn quest_progress_and_task() {
        let q: Quest = serde_json::from_value(serde_json::json!({
            "id": "1",
            "config": { "task_config_v2": { "tasks": {
                "PLAY_ON_DESKTOP": { "type": "PLAY_ON_DESKTOP", "target": 900 },
                "PLAY_ON_XBOX": { "type": "PLAY_ON_XBOX", "target": 900 }
            }, "join_operator": "or" } },
            "user_status": { "enrolled_at": "2026-10-30T15:32:22+00:00", "progress": { "PLAY_ON_DESKTOP": { "value": 450 } } }
        }))
        .unwrap();
        assert_eq!(q.task().unwrap().kind, "PLAY_ON_DESKTOP");
        assert!(q.enrolled() && !q.completed());
        assert!((q.progress() - 0.5).abs() < 1e-6);
        assert!(!q.mobile_only());
    }

    #[test]
    fn one_unreadable_quest_leaves_the_others() {
        let list = QuestList::read(json!({
            "quests": [{ "id": "1", "config": { "rewards_config": { "rewards": "?" } } }, { "id": "2", "config": { "rewards_config": { "rewards": [], "platforms": null } } }],
            "quest_access_suspended_until": "2027-01-03T00:00:00+00:00",
            "quest_enrollment_blocked_until": null,
        }));
        assert_eq!(list.quests.iter().map(|q| q.id.0).collect::<Vec<_>>(), [2]);
        assert_eq!(list.suspended_until.as_deref(), Some("2027-01-03T00:00:00+00:00"));
        assert_eq!(list.blocked_until, None);
        for other in [Value::Null, json!([]), json!("quests"), json!({ "quests": {} })] {
            assert!(QuestList::read(other).quests.is_empty());
        }
    }

    #[test]
    fn a_claim_says_what_discord_web_says() {
        let quest = |kind: u8| -> Quest {
            serde_json::from_value(json!({
                "id": "5",
                "traffic_metadata_sealed": "sealed",
                "config": { "rewards_config": { "platforms": [4], "rewards": [{
                    "type": kind, "orb_quantity": 200, "premium_orb_quantity": 240,
                    "redemption_link": "https://game.example/redeem?code={reward_code}",
                    "messages": { "name": "Hat", "redemption_instructions_by_platform": { "4": "Paste it.", "0": "Other." } }
                }] } }
            }))
            .unwrap()
        };
        let code = quest(reward::CODE);
        assert_eq!(code.claim_body(), json!({ "platform": 0, "location": 11, "is_targeted": false, "metadata_sealed": null, "traffic_metadata_sealed": "sealed" }));
        assert_eq!(quest(reward::IN_GAME).claim_body()["platform"], 4);
        assert_eq!(code.code_instructions(), Some("Paste it."));
        assert_eq!(code.redeem_link(Some("A B&C")).as_deref(), Some("https://game.example/redeem?code=A%20B%26C"));
        assert_eq!((quest(reward::ORBS).orbs(false), quest(reward::ORBS).orbs(true), code.orbs(true)), (Some(200), Some(240), None));

        let answer = json!({ "claimed_at": "2026-12-31T07:00:00+00:00", "errors": [], "entitlements": [
            { "sku_id": "9", "tenant_metadata": { "quest_rewards": { "reward": { "tag": 1, "reward_code": { "code": "ABCD-1234", "platform": 0 } } } } }
        ] });
        let given = QuestClaim::read(&answer).expect("given");
        assert_eq!((given.claimed_at.as_deref(), given.code.as_deref()), (Some("2026-12-31T07:00:00+00:00"), Some("ABCD-1234")));
        assert!(QuestClaim::read(&json!({ "claimed_at": null, "entitlements": [], "errors": [3] })).is_none());
    }
}
