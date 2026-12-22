//! The buffs each manashop item grants, applied inside its purchase.

use cama_db::manashop_rework_repository::{
    BuffData, GrantBuffRequest, ManashopPurchaseEffects, ManashopRepositoryError,
};

pub const HOURS: i64 = 3_600;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BuffType {
    Counterspell,
    Reprieve,
    Aegis,
    Overgrowth,
    Sanctuary,
    BloodPact,
    DarkBargain,
}

impl BuffType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Counterspell => "counterspell",
            Self::Reprieve => "reprieve",
            Self::Aegis => "aegis",
            Self::Overgrowth => "overgrowth",
            Self::Sanctuary => "sanctuary",
            Self::BloodPact => "blood_pact",
            Self::DarkBargain => "dark_bargain",
        }
    }
}

pub struct BuffService<'a> {
    effects: ManashopPurchaseEffects<'a>,
    now: i64,
}

impl<'a> BuffService<'a> {
    #[must_use]
    pub const fn new(effects: ManashopPurchaseEffects<'a>, now: i64) -> Self {
        Self { effects, now }
    }

    pub fn grant_counterspell(
        &self,
        discord_id: i64,
        guild_id: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        self.grant(discord_id, guild_id, BuffType::Counterspell, 24, None, None)
    }

    pub fn grant_reprieve(
        &self,
        discord_id: i64,
        guild_id: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        self.grant(
            discord_id,
            guild_id,
            BuffType::Reprieve,
            24,
            None,
            Some(&protection_pool(25, 0.5, false, true)),
        )
    }

    pub fn grant_aegis(
        &self,
        discord_id: i64,
        guild_id: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        self.grant(
            discord_id,
            guild_id,
            BuffType::Aegis,
            24,
            None,
            Some(&protection_pool(75, 1.0, false, false)),
        )
    }

    pub fn grant_sanctuary(
        &self,
        caster_id: i64,
        guild_id: i64,
        ally_id: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        let mut data = protection_pool(150, 1.0, true, false);
        data.caster_id = Some(caster_id);
        data.ally_id = Some(ally_id);
        data.protected_user_ids = vec![caster_id, ally_id];
        self.grant(
            caster_id,
            guild_id,
            BuffType::Sanctuary,
            24,
            Some(ally_id),
            Some(&data),
        )
    }

    pub fn grant_overgrowth(
        &self,
        discord_id: i64,
        guild_id: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        let data = BuffData {
            charges_remaining: Some(10),
            ..BuffData::default()
        };
        self.effects.refresh_buff(GrantBuffRequest {
            discord_id,
            guild_id: Some(guild_id),
            buff_type: BuffType::Overgrowth.as_str(),
            target_id: None,
            granted_at: self.now,
            expires_at: self.now + 12 * HOURS,
            data: Some(&data),
        })
    }

    pub fn grant_blood_pact(
        &self,
        caster_id: i64,
        guild_id: i64,
        target_id: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        let data = BuffData {
            skimmed_total: Some(0),
            cap: None,
            skim_rate: Some(0.25),
            ..BuffData::default()
        };
        self.grant(
            caster_id,
            guild_id,
            BuffType::BloodPact,
            24,
            Some(target_id),
            Some(&data),
        )
    }

    /// A player who can't repay `amount_due` in a week pays 1,600 JC and plays
    /// five bankruptcy games instead.
    pub fn grant_dark_bargain(
        &self,
        discord_id: i64,
        guild_id: i64,
        amount_due: i64,
        principal: i64,
    ) -> Result<i64, ManashopRepositoryError> {
        let data = BuffData {
            amount_due: Some(amount_due),
            amount_paid: Some(0),
            default_penalty: Some(1_600),
            default_penalty_games: Some(5),
            ..BuffData::default()
        };
        self.effects.grant_dark_bargain(
            GrantBuffRequest {
                discord_id,
                guild_id: Some(guild_id),
                buff_type: BuffType::DarkBargain.as_str(),
                target_id: None,
                granted_at: self.now,
                expires_at: self.now + 24 * 7 * HOURS,
                data: Some(&data),
            },
            principal,
        )
    }

    fn grant(
        &self,
        discord_id: i64,
        guild_id: i64,
        buff_type: BuffType,
        hours: i64,
        target_id: Option<i64>,
        data: Option<&BuffData>,
    ) -> Result<i64, ManashopRepositoryError> {
        self.effects.grant_buff(GrantBuffRequest {
            discord_id,
            guild_id: Some(guild_id),
            buff_type: buff_type.as_str(),
            target_id,
            granted_at: self.now,
            expires_at: self.now + hours * HOURS,
            data,
        })
    }
}

fn protection_pool(capacity: i64, rate: f64, shared: bool, rolling_retroactive: bool) -> BuffData {
    BuffData {
        capacity: Some(capacity),
        capacity_remaining: Some(capacity),
        rate: Some(rate),
        shared: Some(shared),
        rolling_retroactive: Some(rolling_retroactive),
        ..BuffData::default()
    }
}

#[cfg(test)]
#[path = "manashop_rework/tests.rs"]
mod tests;
