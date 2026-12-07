use std::path::Path;
use std::sync::Arc;

use cama_app::ai_services::{PlayerContext, PlayerContextPort};
use cama_db::gambling_stats_repository::{
    GamblingStatsPort, GamblingStatsRepository, GamblingStatsService,
};
use cama_db::loan_repository::LoanRepository;
use cama_db::shop_runtime::ShopRuntimeRepository;

use crate::discord_transport::GuildPlayerNameResolver;

pub(crate) struct ProductionPlayerContext {
    shop: ShopRuntimeRepository,
    gambling: GamblingStatsRepository,
    loans: LoanRepository,
    player_names: Arc<dyn GuildPlayerNameResolver>,
}

impl ProductionPlayerContext {
    pub(crate) fn new(
        path: impl AsRef<Path>,
        player_names: Arc<dyn GuildPlayerNameResolver>,
    ) -> Self {
        Self {
            shop: ShopRuntimeRepository::new(path.as_ref()),
            gambling: GamblingStatsRepository::new(path.as_ref()),
            loans: LoanRepository::new(path.as_ref()),
            player_names,
        }
    }
}

impl PlayerContextPort for ProductionPlayerContext {
    fn player_context(
        &self,
        discord_id: i64,
        guild_id: Option<i64>,
    ) -> Result<Option<PlayerContext>, String> {
        let guild_id = guild_id.unwrap_or_default();
        let Some(player) = self
            .shop
            .player(discord_id, guild_id)
            .map_err(|error| error.to_string())?
        else {
            return Ok(None);
        };
        let games = player.games_played();
        let stats = GamblingStatsService::new(self.gambling.clone())
            .get_player_stats(discord_id, Some(guild_id))
            .ok()
            .flatten();
        let bankruptcies = self
            .gambling
            .player_bankruptcy_count(discord_id, Some(guild_id))
            .unwrap_or_default();
        let loan = self
            .loans
            .get_state(discord_id, Some(guild_id))
            .ok()
            .flatten();
        let username = self
            .player_names
            .names_for_guild(guild_id, &[discord_id])
            .unwrap_or_default()
            .resolve(discord_id);
        Ok(Some(PlayerContext {
            username,
            balance: player.balance,
            debt_amount: (player.balance < 0).then_some(player.balance.saturating_abs()),
            win_rate: (games > 0).then_some(player.wins as f64 / games as f64 * 100.0),
            degen_score: stats.as_ref().map(|stats| stats.degen_score.total),
            bankruptcy_count: bankruptcies,
            total_bets: stats.as_ref().map_or(0, |stats| stats.total_bets),
            total_loans: loan.map_or(0, |state| state.total_loans_taken),
            negative_loans: loan.map_or(0, |state| state.negative_loans_taken),
            total_fees_paid: loan.map_or(0, |state| state.total_fees_paid),
            biggest_win: stats.as_ref().map(|stats| stats.biggest_win),
            biggest_loss: stats
                .as_ref()
                .map(|stats| stats.biggest_loss.saturating_abs()),
            bet_win_rate: stats.as_ref().map(|stats| stats.win_rate * 100.0),
            times_in_debt: bankruptcies,
            lowest_balance: player.lowest_balance,
        }))
    }
}
