use super::*;
mod configuration_tests;
mod failed_launch_tests;
mod manual_replacement_tests;
mod reconciliation_tests;
mod recorded_cleanup_tests;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[tokio::test]
async fn steam_lobby_slots_allow_any_order_on_the_correct_team_without_kicks() {
    let f = Fixture::new(false);
    f.worker.tick(&f.port, 100).await.unwrap();
    {
        let mut lobby = f.port.lobby.lock().unwrap();
        for member in &mut lobby.as_mut().unwrap().members {
            // Reverse the shuffle order using real GC slot numbers, including
            // slot 5 on each side, which previously triggered a team kick.
            *member = steam::lobby_seat(cama_steam::LobbyMember {
                steam_id: dota_lobby::STEAM_INDIVIDUAL_BASE + u64::from(member.account_id),
                account_id: member.account_id,
                hero_id: 0,
                team: if member.side == Some(Side::Radiant) {
                    cama_steam::Team::Radiant
                } else {
                    cama_steam::Team::Dire
                },
                name: String::new(),
                slot: 5 - (member.account_id - 1) % 5,
                party_id: None,
                coach_team: None,
            });
        }
    }
    f.worker.tick(&f.port, 101).await.unwrap();
    f.worker.tick(&f.port, 111).await.unwrap();
    assert_eq!(f.session().phase, Phase::Launching);
    let calls = f.port.calls.lock().unwrap();
    assert!(calls.iter().any(|call| call == "launch"));
    assert!(
        !calls
            .iter()
            .any(|call| call.starts_with("pool:") || call.starts_with("kick:"))
    );
}

fn link_alternate(f: &Fixture) {
    let links = OpenDotaPlayerRepository::new(&f.worker.path);
    links.add_steam_id(1, 1, true, 100).unwrap();
    links.add_steam_id(1, 101, false, 100).unwrap();
}

#[tokio::test]
async fn linked_alternate_is_seated_and_persisted_for_result_recording() {
    let f = Fixture::new(false);
    link_alternate(&f);
    f.worker.tick(&f.port, 100).await.unwrap();
    f.port.lobby.lock().unwrap().as_mut().unwrap().members[0].account_id = 101;
    f.worker.tick(&f.port, 101).await.unwrap();
    assert_eq!(f.state().roster[0].steam_account_id, 101);
    assert!(!f.port.calls.lock().unwrap().iter().any(|c| c == "kick:101"));
    f.worker.tick(&f.port, 111).await.unwrap();
    assert_eq!(f.session().phase, Phase::Launching);
    f.complete(Some("radiant"));
    f.port.details.lock().unwrap().as_mut().unwrap().players[0].account32 = 101;
    f.worker.tick(&f.port, 200).await.unwrap();
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn linked_alternate_on_wrong_side_returns_to_pool_without_lobby_kick() {
    let f = Fixture::new(false);
    link_alternate(&f);
    f.worker.tick(&f.port, 100).await.unwrap();
    {
        let mut lobby = f.port.lobby.lock().unwrap();
        let member = &mut lobby.as_mut().unwrap().members[0];
        member.account_id = 101;
        member.side = Some(Side::Dire);
    }
    f.worker.tick(&f.port, 101).await.unwrap();
    let calls = f.port.calls.lock().unwrap();
    assert!(calls.iter().any(|c| c == "pool:101"));
    assert!(!calls.iter().any(|c| c == "kick:101" || c == "launch"));
}

#[tokio::test]
async fn two_linked_accounts_cannot_replace_a_missing_teammate() {
    let f = Fixture::new(false);
    link_alternate(&f);
    f.worker.tick(&f.port, 100).await.unwrap();
    f.port.lobby.lock().unwrap().as_mut().unwrap().members[1].account_id = 101;
    f.worker.tick(&f.port, 101).await.unwrap();
    assert_eq!(f.state().roster[0].steam_account_id, 1);
    assert!(f.port.calls.lock().unwrap().iter().any(|c| c == "kick:101"));
    assert!(!f.port.calls.lock().unwrap().iter().any(|c| c == "launch"));
}

#[tokio::test]
async fn steam64_linked_alternate_can_replace_a_primary_waiting_in_the_pool() {
    let f = Fixture::new(false);
    OpenDotaPlayerRepository::new(&f.worker.path)
        .add_steam_id(
            1,
            (dota_lobby::STEAM_INDIVIDUAL_BASE + 101) as i64,
            false,
            100,
        )
        .unwrap();
    f.worker.tick(&f.port, 100).await.unwrap();
    {
        let mut lobby = f.port.lobby.lock().unwrap();
        let lobby = lobby.as_mut().unwrap();
        let mut primary = lobby.members[0];
        primary.side = None;
        lobby.members[0].account_id = 101;
        lobby.members.push(primary);
    }
    f.worker.tick(&f.port, 101).await.unwrap();
    assert_eq!(f.state().roster[0].steam_account_id, 101);
    assert_eq!(f.session().phase, Phase::Launching);
    assert!(!f.port.calls.lock().unwrap().iter().any(|c| c == "kick:101"));
}

#[tokio::test]
async fn account_selection_stays_frozen_after_launch() {
    let f = Fixture::new(false);
    link_alternate(&f);
    f.launch().await;
    f.port.lobby.lock().unwrap().as_mut().unwrap().members[0].account_id = 101;
    f.complete(Some("radiant"));
    f.port.details.lock().unwrap().as_mut().unwrap().players[0].account32 = 101;
    f.worker.tick(&f.port, 200).await.unwrap();
    assert_eq!(f.state().roster[0].steam_account_id, 1);
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

struct FakePort {
    prepare_create_error: Mutex<Option<String>>,
    manual_during_prepare: AtomicBool,
    configure_behavior: Mutex<&'static str>,
    destroy_behavior: Mutex<&'static str>,
    lobby: Mutex<Option<HostLobby>>,
    snapshot_error: Mutex<Option<String>>,
    observation_stale: std::sync::atomic::AtomicBool,
    lobby_on_fresh_check: Mutex<Option<HostLobby>>,
    snapshot_calls: AtomicUsize,
    fail_snapshot_at: AtomicUsize,
    details: Mutex<Option<HostMatchDetails>>,
    details_error: Mutex<Option<String>>,
    calls: Mutex<Vec<String>>,
    lose_create_reply: bool,
    path: PathBuf,
    pending: i64,
}

#[async_trait]
impl DotaHostPort for FakePort {
    async fn prepare_lobby_creation(&self) -> Result<(), String> {
        if let Some(error) = self.prepare_create_error.lock().unwrap().clone() {
            return Err(error);
        }
        if self.manual_during_prepare.swap(false, Ordering::SeqCst) {
            guild_operator_command(self.path.clone(), "manual", 1, Some(self.pending)).await?;
        }
        Ok(())
    }
    async fn betting_observation_fresh(&self) -> bool {
        if let Some(lobby) = self.lobby_on_fresh_check.lock().unwrap().take() {
            *self.lobby.lock().unwrap() = Some(lobby);
        }
        !self.observation_stale.load(Ordering::SeqCst)
    }
    async fn snapshot(&self) -> Result<Option<HostLobby>, String> {
        let call = self.snapshot_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_snapshot_at.load(Ordering::SeqCst) == call {
            return Err("final snapshot failed".into());
        }
        if let Some(error) = self.snapshot_error.lock().unwrap().clone() {
            return Err(error);
        }
        Ok(self.lobby.lock().unwrap().clone())
    }
    async fn create(&self, settings: &LobbySettings) -> Result<(), String> {
        self.calls.lock().unwrap().push("create".into());
        *self.lobby.lock().unwrap() = Some(lobby(settings));
        if self.lose_create_reply {
            Err("ambiguous response".into())
        } else {
            Ok(())
        }
    }
    async fn invite(&self, _: u64, account: u32) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("invite:{account}"));
        Ok(())
    }
    async fn configure(&self, lobby_id: u64, settings: &LobbySettings) -> Result<(), String> {
        self.calls.lock().unwrap().push("configure".into());
        let behavior = *self.configure_behavior.lock().unwrap();
        if behavior == "ignore" {
            return Ok(());
        }
        let mut current = self.lobby.lock().unwrap();
        let current = current.as_mut().unwrap();
        assert_eq!(current.id, lobby_id);
        current.server_region = settings.server_region;
        current.game_mode = settings.game_mode;
        current.first_pick_radiant = settings.first_pick_radiant;
        current.tv_delay = settings.tv_delay;
        current.league_id = settings.league_id;
        current.visibility = settings.visibility;
        if behavior == "lost_reply" {
            return Err("configuration reply lost".into());
        }
        Ok(())
    }
    async fn move_host_to_pool(&self, _: u64) -> Result<(), String> {
        if let Some(lobby) = self.lobby.lock().unwrap().as_mut()
            && let Some(host) = lobby
                .members
                .iter_mut()
                .find(|member| member.account_id == 99)
        {
            host.side = None;
        }
        Ok(())
    }
    async fn kick_from_team(&self, _: u64, account: u32) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("pool:{account}"));
        if let Some(lobby) = self.lobby.lock().unwrap().as_mut()
            && let Some(member) = lobby
                .members
                .iter_mut()
                .find(|member| member.account_id == account)
        {
            member.side = None;
        }
        Ok(())
    }
    async fn kick(&self, _: u64, account: u32) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("kick:{account}"));
        if let Some(lobby) = self.lobby.lock().unwrap().as_mut() {
            lobby.members.retain(|member| member.account_id != account);
        }
        Ok(())
    }
    async fn launch(&self, _: u64) -> Result<(), String> {
        let pending = PendingMatchRepository::new(&self.path)
            .pending_match(1, self.pending)
            .unwrap()
            .unwrap();
        assert_ne!(
            pending.state.extra.get("dota_betting_closed"),
            Some(&true.into())
        );
        self.calls.lock().unwrap().push("launch".into());
        self.lobby.lock().unwrap().as_mut().unwrap().stage = LobbyStage::Allocating;
        Ok(())
    }
    async fn destroy(&self, _: u64) -> Result<(), String> {
        self.calls.lock().unwrap().push("destroy".into());
        if *self.destroy_behavior.lock().unwrap() == "ignore" {
            return Ok(());
        }
        *self.lobby.lock().unwrap() = None;
        if *self.destroy_behavior.lock().unwrap() == "lost_reply" {
            return Err("destroy reply lost".into());
        }
        Ok(())
    }
    async fn match_details(&self, match_id: u64) -> Result<HostMatchDetails, String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("details:{match_id}"));
        if let Some(error) = self.details_error.lock().unwrap().clone() {
            return Err(error);
        }
        self.details
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "unavailable".into())
    }
}

struct Recorder {
    statistics: Mutex<Option<serde_json::Value>>,
    count: AtomicUsize,
    failures: AtomicUsize,
    path: PathBuf,
}
#[async_trait]
impl HostedMatchRecorder for Recorder {
    async fn betting_window_changed(&self, _: i64, _: i64) -> Result<(), String> {
        Ok(())
    }
    fn try_acquire_launch_guard(&self, _: i64, _: i64) -> Option<Box<dyn Send>> {
        Some(Box::new(()))
    }
    async fn record(&self, result: HostedMatchResult) -> Result<i64, String> {
        *self.statistics.lock().unwrap() = result.postgame_statistics.clone();
        self.count.fetch_add(1, Ordering::SeqCst);
        if self
            .failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err("temporary settlement failure".into());
        }
        PendingMatchRepository::new(&self.path)
            .delete_pending_match(result.guild_id, result.pending_match_id)
            .unwrap();
        Ok(123)
    }
}

fn lobby(settings: &LobbySettings) -> HostLobby {
    HostLobby {
        launch_history: HostLaunchHistory::default(),
        id: 777,
        name: settings.name.clone(),
        owner_account_id: 99,
        league_id: settings.league_id,
        game_mode: settings.game_mode,
        server_region: settings.server_region,
        first_pick_radiant: settings.first_pick_radiant,
        cheats: false,
        fill_bots: false,
        spectating: true,
        tv_delay: settings.tv_delay,
        visibility: settings.visibility,
        stage: LobbyStage::Gathering,
        game_state: None,
        members: (1..=10)
            .map(|id| LobbySeat {
                account_id: id,
                side: Some(if id <= 5 { Side::Radiant } else { Side::Dire }),
                slot: (id - 1) % 5,
            })
            .collect(),
        match_id: None,
        server_id: None,
        winner: None,
    }
}

struct Fixture {
    _db: tempfile::NamedTempFile,
    worker: DotaHostWorker,
    port: FakePort,
    recorder: Arc<Recorder>,
    pending: i64,
}
impl Fixture {
    fn new(lose_create_reply: bool) -> Self {
        Self::new_at(lose_create_reply, 100)
    }

    fn new_at(lose_create_reply: bool, created_at: i64) -> Self {
        let db = tempfile::NamedTempFile::new().unwrap();
        crate::test_support::initialize_test_database(db.path()).unwrap();
        let config = DotaHostConfig::from_lookup(|key| {
            match key {
                "DOTA_HOST_ENABLED" => Some("true"),
                "DOTA_HOST_GUILD_IDS" => Some("1"),
                "DOTA_STEAM_USERNAME" => Some("bot"),
                "DOTA_BOT_ACCOUNT_ID" => Some("99"),
                _ => None,
            }
            .map(str::to_owned)
        })
        .unwrap()
        .unwrap();
        let pending = PendingMatchRepository::new(db.path())
            .create_pending_match(
                1,
                &cama_db::match_runtime::PendingMatchState {
                    radiant_team_ids: (1..=5).collect(),
                    dire_team_ids: (6..=10).collect(),
                    shuffle_timestamp: Some(100),
                    bet_lock_until: Some(1000),
                    ..Default::default()
                },
            )
            .unwrap()
            .pending_match_id;
        let state = SessionState {
            manual_record_override: None,
            configuration: None,
            last_configuration: None,
            test_mode: DotaHostTestMode::Off,
            simulated_winner: None,
            start_mode: StartMode::Automatic,
            manual_start_requested: false,
            settings: LobbySettings {
                name: format!("Cama 1:{pending}"),
                password: String::new(),
                visibility: 0,
                league_id: 123,
                game_mode: 2,
                server_region: 1,
                first_pick_radiant: Some(true),
                tv_delay: 2,
            },
            roster: (1..=10)
                .map(|id| HostedMatchRosterEntry {
                    discord_id: i64::from(id),
                    steam_account_id: id,
                    radiant: id <= 5,
                })
                .collect(),
            channel_id: None,
            message_id: None,
            last_message: String::new(),
            last_message_at: 0,
            status_failures: 0,
            status_retry_at: 0,
            pending_status: None,
            resolution: None,
            resolution_history: Vec::new(),
            betting_control_audit: Vec::new(),
            last_invite_at: 0,
            create_requested_at: None,
            launch_requested_at: None,
            lobby_recreation: None,
            failed_launches: Vec::new(),
            lobby_cleanup: Default::default(),
            allocation_observed_at: None,
            last_allocation_log_at: None,
            betting_closed: false,
            cancel_requested: false,
            resume_requested: false,
            recorded_match_id: None,
            replay: None,
            postgame_statistics: None,
            archive: None,
            replay_last_attempt: 0,
            replay_error: None,
            last_result_poll: 0,
            lobby_deadline: 0,
            recording_failures: 0,
            server_id: None,
        };
        DotaSessionRepository::new(db.path())
            .claim_session(
                1,
                pending,
                "99",
                serde_json::to_value(state).unwrap(),
                created_at,
            )
            .unwrap();
        let recorder = Arc::new(Recorder {
            statistics: Mutex::new(None),
            count: AtomicUsize::new(0),
            failures: AtomicUsize::new(0),
            path: db.path().into(),
        });
        let live = crate::dota_live::DotaLiveFeed::new(&config).unwrap();
        let worker = DotaHostWorker::new(
            db.path(),
            config,
            recorder.clone(),
            Arc::new(crate::SerenityDiscordTransport::default()),
            live,
        );
        let port = FakePort {
            prepare_create_error: Mutex::new(None),
            manual_during_prepare: AtomicBool::new(false),
            configure_behavior: Mutex::new("normal"),
            destroy_behavior: Mutex::new("normal"),
            lobby: Mutex::new(None),
            snapshot_error: Mutex::new(None),
            observation_stale: std::sync::atomic::AtomicBool::new(false),
            lobby_on_fresh_check: Mutex::new(None),
            snapshot_calls: AtomicUsize::new(0),
            fail_snapshot_at: AtomicUsize::new(0),
            details: Mutex::new(None),
            details_error: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            lose_create_reply,
            path: db.path().into(),
            pending,
        };
        Self {
            _db: db,
            worker,
            port,
            recorder,
            pending,
        }
    }
    fn session(&self) -> DotaSessionRecord {
        DotaSessionRepository::new(&self.worker.path)
            .session(1, self.pending)
            .unwrap()
            .unwrap()
    }
    fn state(&self) -> SessionState {
        serde_json::from_value(self.session().payload).unwrap()
    }
    fn update_state(&self, apply: impl FnOnce(&mut DotaSessionRecord, &mut SessionState)) {
        let mut record = self.session();
        let mut state: SessionState = serde_json::from_value(record.payload.clone()).unwrap();
        apply(&mut record, &mut state);
        record.payload = serde_json::to_value(state).unwrap();
        DotaSessionRepository::new(&self.worker.path)
            .update(&record, record.revision, 120)
            .unwrap();
    }
    async fn launch(&self) {
        self.worker.tick(&self.port, 100).await.unwrap();
        self.worker.tick(&self.port, 101).await.unwrap();
        self.worker.tick(&self.port, 111).await.unwrap();
        assert_eq!(self.session().phase, Phase::Launching);
    }
    fn complete(&self, winner: Option<&str>) {
        let mut lobby = self.port.lobby.lock().unwrap();
        let lobby = lobby.as_mut().unwrap();
        lobby.stage = LobbyStage::Postgame;
        lobby.game_state = Some(6);
        lobby.match_id = Some(888);
        lobby.server_id = Some(999);
        *self.port.details.lock().unwrap() = Some(HostMatchDetails {
            match_id: 888,
            league_id: 123,
            winner: winner.map(str::to_owned),
            finished: true,
            players: (1..=10)
                .map(|id| HostedMatchPlayer {
                    account32: id,
                    radiant: id <= 5,
                })
                .collect(),
            replay: ReplayMetadata::NotRecorded,
            postgame_statistics: None,
        });
    }

    fn running(&self, game_state: Option<i32>) {
        let mut lobby = self.port.lobby.lock().unwrap();
        let lobby = lobby.as_mut().unwrap();
        lobby.stage = LobbyStage::Running;
        lobby.game_state = game_state;
        lobby.match_id = Some(888);
        lobby.server_id = Some(999);
        *self.port.details.lock().unwrap() = Some(HostMatchDetails {
            match_id: 888,
            league_id: 123,
            winner: None,
            finished: false,
            players: Vec::new(),
            replay: ReplayMetadata::Pending,
            postgame_statistics: None,
        });
    }

    fn betting_open(&self, now: i64) -> bool {
        PendingMatchRepository::new(&self.worker.path)
            .pending_match(1, self.pending)
            .unwrap()
            .unwrap()
            .state
            .betting_open(now)
    }

    fn preview(mode: DotaHostTestMode, link_real: bool) -> Self {
        let mut f = Self::new(false);
        f.worker.config.test_mode = mode;
        PendingMatchRepository::new(&f.worker.path)
            .configure_dota_host_routing(Some(cama_db::match_runtime::DotaHostRouting {
                account_key: "99".into(),
                guild_ids: vec![1],
            }))
            .unwrap();
        rusqlite::Connection::open(&f.worker.path)
            .unwrap()
            .execute(
                "DELETE FROM dota_sessions WHERE guild_id=1 AND pending_match_id=?1",
                [f.pending],
            )
            .unwrap();
        let repo = PendingMatchRepository::new(&f.worker.path);
        let mut pending = repo.pending_match(1, f.pending).unwrap().unwrap();
        pending
            .state
            .extra
            .insert("dota_host_account_key".into(), "99".into());
        repo.replace_pending_match_for_tests(1, f.pending, &pending.state)
            .unwrap();
        GuildConfigRepository::new(&f.worker.path, false)
            .set_league_id(1, 123)
            .unwrap();
        let links = OpenDotaPlayerRepository::new(&f.worker.path);
        for id in 1..=10 {
            if link_real || id != 1 {
                links.add_steam_id(id, id, true, 100).unwrap();
            }
        }
        f
    }
}

#[tokio::test]
async fn latest_operator_intent_wins_when_cancel_follows_resume() {
    for local_cli in [false, true] {
        let f = Fixture::new(false);
        f.update_state(|record, state| {
            record.phase = Phase::NeedsReview;
            state.resume_requested = true;
            state.manual_start_requested = true;
        });
        if local_cli {
            operator_command(f.worker.path.clone(), "cancel", Some(1), Some(f.pending))
                .await
                .unwrap();
        } else {
            guild_operator_command(f.worker.path.clone(), "cancel", 1, Some(f.pending))
                .await
                .unwrap();
        }
        let state: SessionState = serde_json::from_value(f.session().payload).unwrap();
        assert!(state.cancel_requested);
        assert!(!state.resume_requested);
        assert!(!state.manual_start_requested);
        f.worker.tick(&f.port, 125).await.unwrap();
        assert_eq!(f.session().phase, Phase::Cancelled);
        assert!(
            !f.port
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|call| call == "launch")
        );
    }
}

#[tokio::test]
async fn manual_hosting_snapshot_skips_discovery_and_steam_entirely() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    let repo = PendingMatchRepository::new(&f.worker.path);
    let mut pending = repo.pending_match(1, f.pending).unwrap().unwrap();
    pending.state.extra.insert(
        "dota_hosting".into(),
        serde_json::json!({"hosting":"manual"}),
    );
    repo.replace_pending_match_for_tests(1, f.pending, &pending.state)
        .unwrap();
    f.worker.tick(&f.port, 100).await.unwrap();
    assert!(f.port.calls.lock().unwrap().is_empty());
    assert!(
        DotaSessionRepository::new(&f.worker.path)
            .session(1, f.pending)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn invalid_hosting_options_on_one_match_do_not_block_discovery_of_others() {
    let f = Fixture::preview(DotaHostTestMode::Simulated, true);
    let repo = PendingMatchRepository::new(&f.worker.path);
    let mut bad = repo.pending_match(1, f.pending).unwrap().unwrap().state;
    // Sorted ahead of the valid match. Creation validates options, but a row
    // saved before that validation (or since tightened) can still hold them.
    bad.shuffle_timestamp = Some(1);
    let bad_id = repo.create_pending_match(1, &bad).unwrap().pending_match_id;
    bad.extra
        .insert("dota_hosting".into(), serde_json::json!({"region": 500}));
    repo.replace_pending_match_for_tests(1, bad_id, &bad)
        .unwrap();
    let bad = bad_id;

    f.worker.tick(&f.port, 100).await.unwrap();

    let sessions = DotaSessionRepository::new(&f.worker.path);
    assert!(sessions.session(1, bad).unwrap().is_none());
    assert!(sessions.session(1, f.pending).unwrap().is_some());
}

#[tokio::test]
async fn hosting_options_are_frozen_and_override_environment_defaults() {
    let f = Fixture::preview(DotaHostTestMode::Simulated, true);
    let repo = PendingMatchRepository::new(&f.worker.path);
    let mut pending = repo.pending_match(1, f.pending).unwrap().unwrap();
    pending.state.extra.insert("dota_hosting".into(), serde_json::json!({"region":3,"game_mode":23,"tv_delay":0,"league_id":456,"first_pick":"dire","start":"manual"}));
    repo.replace_pending_match_for_tests(1, f.pending, &pending.state)
        .unwrap();
    GuildConfigRepository::new(&f.worker.path, false)
        .update_dota_hosting_options(
            1,
            &DotaHostingOptions {
                region: Some(31),
                hosting: Some(HostingMode::Manual),
                ..Default::default()
            },
        )
        .unwrap();
    f.worker.tick(&f.port, 100).await.unwrap();
    let saved: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert_eq!(saved.settings.server_region, 3);
    assert_eq!(saved.settings.game_mode, 23);
    assert_eq!(saved.settings.tv_delay, 0);
    assert_eq!(saved.settings.league_id, 456);
    assert_eq!(saved.settings.first_pick_radiant, Some(false));
    assert_eq!(saved.start_mode, StartMode::Manual);
}

#[tokio::test]
async fn manual_start_waits_for_admin_and_does_not_bypass_roster_checks() {
    let f = Fixture::new(false);
    f.update_state(|_, state| state.start_mode = StartMode::Manual);
    for now in [100, 101, 111] {
        f.worker.tick(&f.port, now).await.unwrap();
    }
    assert_eq!(f.session().phase, Phase::Gathering);
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "launch")
    );
    assert!(
        guild_operator_command(f.worker.path.clone(), "start", 2, Some(f.pending))
            .await
            .is_err()
    );
    guild_operator_command(f.worker.path.clone(), "start", 1, Some(f.pending))
        .await
        .unwrap();
    f.port.lobby.lock().unwrap().as_mut().unwrap().members[0].side = Some(Side::Dire);
    f.worker.tick(&f.port, 120).await.unwrap();
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "launch")
    );
    f.port.lobby.lock().unwrap().as_mut().unwrap().members[0].side = Some(Side::Radiant);
    f.worker.tick(&f.port, 125).await.unwrap();
    assert!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "launch")
    );
}

#[tokio::test]
async fn manual_handoff_cleans_owned_preview_but_preserves_pending_match() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    f.worker.tick(&f.port, 100).await.unwrap();
    f.worker.tick(&f.port, 105).await.unwrap();
    assert!(
        guild_operator_command(f.worker.path.clone(), "start", 1, Some(f.pending))
            .await
            .is_err()
    );
    guild_operator_command(f.worker.path.clone(), "manual", 1, Some(f.pending))
        .await
        .unwrap();
    f.worker.tick(&f.port, 110).await.unwrap();
    f.worker.tick(&f.port, 115).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);
    assert!(f.port.lobby.lock().unwrap().is_none());
    let pending = PendingMatchRepository::new(&f.worker.path)
        .pending_match(1, f.pending)
        .unwrap()
        .unwrap();
    assert_eq!(
        DotaHostingOptions::from_extra(&pending.state.extra)
            .unwrap()
            .hosting,
        Some(HostingMode::Manual)
    );
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn hosted_admin_status_is_guild_scoped_and_handoff_rejects_started_games() {
    let f = Fixture::new(false);
    assert!(
        guild_operator_command(f.worker.path.clone(), "status", 2, None)
            .await
            .unwrap()
            .contains("No Dota")
    );
    f.launch().await;
    assert!(
        guild_operator_command(f.worker.path.clone(), "manual", 1, Some(f.pending))
            .await
            .is_err()
    );
    assert!(
        !serde_json::from_value::<SessionState>(f.session().payload)
            .unwrap()
            .cancel_requested
    );
}

#[tokio::test(start_paused = true)]
async fn simulation_obeys_manual_start_before_running_stages() {
    let f = Fixture::preview(DotaHostTestMode::Simulated, true);
    let repo = PendingMatchRepository::new(&f.worker.path);
    let mut pending = repo.pending_match(1, f.pending).unwrap().unwrap();
    pending
        .state
        .extra
        .insert("dota_hosting".into(), serde_json::json!({"start":"manual"}));
    repo.replace_pending_match_for_tests(1, f.pending, &pending.state)
        .unwrap();
    let port = simulated::connect(&f.worker.config);
    f.worker.tick(port.as_ref(), 100).await.unwrap();
    f.worker.tick(port.as_ref(), 105).await.unwrap();
    tokio::time::advance(Duration::from_secs(3)).await;
    f.worker.tick(port.as_ref(), 110).await.unwrap();
    assert_eq!(f.session().phase, Phase::Gathering);
    guild_operator_command(f.worker.path.clone(), "start", 1, None)
        .await
        .unwrap();
    f.worker.tick(port.as_ref(), 115).await.unwrap();
    assert_eq!(f.session().phase, Phase::Launching);
}

#[tokio::test]
async fn real_lobby_preview_invites_linked_players_and_never_launches_or_settles() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    f.worker.tick(&f.port, 100).await.unwrap();
    let saved: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert_eq!(saved.test_mode, DotaHostTestMode::RealLobby);
    assert_eq!(saved.settings.name, format!("Cama TEST #{}", f.pending));
    assert_eq!(saved.roster.len(), 10);
    assert_eq!(saved.settings.visibility, 2);
    assert_eq!(saved.settings.league_id, 123);
    assert_eq!(saved.settings.server_region, 27);
    f.port.lobby.lock().unwrap().as_mut().unwrap().members = vec![LobbySeat {
        account_id: 99,
        side: Some(Side::Radiant),
        slot: 0,
    }];
    f.worker.tick(&f.port, 101).await.unwrap();
    let invited: std::collections::BTreeSet<_> = f
        .port
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|call| call.strip_prefix("invite:")?.parse::<u32>().ok())
        .collect();
    assert_eq!(invited, (1..=10).collect());
    assert!(
        f.port.lobby.lock().unwrap().as_ref().unwrap().members[0]
            .side
            .is_none()
    );
    // Even ten observed playing accounts must not make a preview launch.
    f.port.lobby.lock().unwrap().as_mut().unwrap().members = lobby(&saved.settings).members;
    for now in [110, 120, 180] {
        f.worker.tick(&f.port, now).await.unwrap();
    }
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "launch" || c.starts_with("details:"))
    );
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
    f.update_state(|_, state| state.cancel_requested = true);
    f.worker.tick(&f.port, 190).await.unwrap();
    f.worker.tick(&f.port, 195).await.unwrap();
    assert!(f.port.lobby.lock().unwrap().is_none());
    assert_eq!(f.session().phase, Phase::Cancelled);
    assert!(
        PendingMatchRepository::new(&f.worker.path)
            .pending_match(1, f.pending)
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn real_lobby_preview_returns_wrong_side_player_to_pool_and_preserves_correct_side() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    f.worker.tick(&f.port, 100).await.unwrap();
    {
        let mut current = f.port.lobby.lock().unwrap();
        let lobby_state = current.as_mut().unwrap();
        lobby_state.members = lobby(
            &serde_json::from_value::<SessionState>(f.session().payload)
                .unwrap()
                .settings,
        )
        .members;
        lobby_state.members[0].side = Some(Side::Dire);
    }
    f.worker.tick(&f.port, 101).await.unwrap();
    assert!(f.port.calls.lock().unwrap().contains(&"pool:1".to_owned()));
    assert!(
        f.port.lobby.lock().unwrap().as_ref().unwrap().members[0]
            .side
            .is_none()
    );
    f.port.calls.lock().unwrap().clear();
    // The unassigned player is left in the pool until they choose their side.
    f.worker.tick(&f.port, 110).await.unwrap();
    assert!(f.port.calls.lock().unwrap().is_empty());
    for slot in [1, 5] {
        {
            let mut lobby = f.port.lobby.lock().unwrap();
            let player = &mut lobby.as_mut().unwrap().members[0];
            player.side = Some(Side::Radiant);
            player.slot = slot;
        }
        f.worker.tick(&f.port, 120 + i64::from(slot)).await.unwrap();
        assert!(f.port.calls.lock().unwrap().is_empty());
        assert_eq!(
            f.port.lobby.lock().unwrap().as_ref().unwrap().members[0].side,
            Some(Side::Radiant)
        );
    }
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn discovery_rejects_incomplete_links_and_legacy_placeholder_rosters() {
    for (mode, linked, placeholder) in [
        (DotaHostTestMode::Off, true, true),
        (DotaHostTestMode::RealLobby, false, false),
        (DotaHostTestMode::RealLobby, true, true),
        (DotaHostTestMode::Simulated, true, true),
    ] {
        let f = Fixture::preview(mode, linked);
        if placeholder {
            let repo = PendingMatchRepository::new(&f.worker.path);
            let mut pending = repo.pending_match(1, f.pending).unwrap().unwrap();
            pending.state.dire_team_ids[4] = -10;
            repo.replace_pending_match_for_tests(1, f.pending, &pending.state)
                .unwrap();
        }
        f.worker.tick(&f.port, 100).await.unwrap();
        assert!(
            DotaSessionRepository::new(&f.worker.path)
                .session(1, f.pending)
                .unwrap()
                .is_none()
        );
        assert!(f.port.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn historical_preview_with_placeholder_seats_releases_the_host() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    f.worker.tick(&f.port, 100).await.unwrap();
    let mut record = f.session();
    record.payload["roster"].as_array_mut().unwrap().truncate(1);
    record.payload["fake_roster"] = serde_json::json!([[-1, true], [-2, false]]);
    DotaSessionRepository::new(&f.worker.path)
        .update(&record, record.revision, 101)
        .unwrap();
    f.port.calls.lock().unwrap().clear();
    f.worker.tick(&f.port, 102).await.unwrap();
    f.worker.tick(&f.port, 103).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);
    assert!(f.port.lobby.lock().unwrap().is_none());
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "launch" || call.starts_with("invite:"))
    );
}

#[tokio::test]
async fn historical_preview_is_quarantined_before_production_steam_actions() {
    let mut f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    f.worker.tick(&f.port, 100).await.unwrap();
    f.worker.config.test_mode = DotaHostTestMode::Off;
    f.port.calls.lock().unwrap().clear();
    f.worker.tick(&f.port, 110).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(f.port.calls.lock().unwrap().is_empty());
    f.update_state(|_, state| state.cancel_requested = true);
    f.worker.tick(&f.port, 120).await.unwrap();
    f.worker.tick(&f.port, 125).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(f.port.calls.lock().unwrap().is_empty());
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn real_preview_never_records_or_destroys_an_externally_started_game() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    f.worker.tick(&f.port, 100).await.unwrap();
    {
        let mut current = f.port.lobby.lock().unwrap();
        let lobby = current.as_mut().unwrap();
        lobby.stage = LobbyStage::Postgame;
        lobby.match_id = Some(888);
        lobby.winner = Some("radiant".to_owned());
    }
    f.worker.tick(&f.port, 110).await.unwrap();
    f.update_state(|_, state| state.cancel_requested = true);
    f.worker.tick(&f.port, 120).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "destroy" || c == "launch" || c.starts_with("details:"))
    );
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn enabling_test_mode_cannot_adopt_an_existing_production_session() {
    let mut f = Fixture::new(false);
    // Older payloads omit the new discriminator and remain production-only.
    let mut record = f.session();
    record.payload.as_object_mut().unwrap().remove("test_mode");
    DotaSessionRepository::new(&f.worker.path)
        .update(&record, record.revision, 101)
        .unwrap();
    f.worker.config.test_mode = DotaHostTestMode::RealLobby;
    f.worker.tick(&f.port, 110).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(f.port.calls.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn simulated_worker_runs_linked_roster_to_result_without_recording_or_betting_changes() {
    let mut f = Fixture::preview(DotaHostTestMode::Simulated, true);
    let discord = Arc::new(TestDiscord::default());
    f.worker.discord = discord.clone();
    let port = simulated::connect(&f.worker.config);
    let pending = PendingMatchRepository::new(&f.worker.path)
        .pending_match(1, f.pending)
        .unwrap()
        .unwrap();
    f.worker.tick(port.as_ref(), 100).await.unwrap();
    f.update_state(|_, state| state.channel_id = Some(999));
    f.worker.tick(port.as_ref(), 105).await.unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    f.worker.tick(port.as_ref(), 110).await.unwrap();
    assert_eq!(f.session().phase, Phase::Launching);
    for (seconds, now) in [(5, 115), (20, 135), (20, 155), (20, 175)] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        f.worker.tick(port.as_ref(), now).await.unwrap();
    }
    let saved: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert_eq!(saved.simulated_winner.as_deref(), Some("radiant"));
    assert!(saved.cancel_requested);
    f.worker.tick(port.as_ref(), 180).await.unwrap();
    f.worker.tick(port.as_ref(), 185).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);
    assert!(f.session().valve_match_id.is_none());
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
    let messages = discord.sent.lock().unwrap();
    let content = &messages.last().unwrap().1.response.content;
    assert!(content.contains("SIMULATED result: radiant wins"));
    assert!(content.contains("No match result, ratings, or bets were settled"));
    assert_eq!(
        PendingMatchRepository::new(&f.worker.path)
            .pending_match(1, f.pending)
            .unwrap()
            .unwrap()
            .state,
        pending.state
    );
}

#[tokio::test]
async fn removing_pending_match_cleans_up_real_preview_without_recording() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    f.worker.tick(&f.port, 100).await.unwrap();
    PendingMatchRepository::new(&f.worker.path)
        .delete_pending_match(1, f.pending)
        .unwrap();
    for now in [110, 115, 120] {
        f.worker.tick(&f.port, now).await.unwrap();
    }
    assert_eq!(f.session().phase, Phase::Cancelled);
    assert!(f.port.lobby.lock().unwrap().is_none());
    assert!(f.port.calls.lock().unwrap().contains(&"destroy".to_owned()));
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn absent_manual_override_is_not_serialized_as_a_replacement() {
    let f = Fixture::new(false);
    assert!(f.session().payload.get("manual_record_override").is_none());
    let mut payload = f.session().payload;
    payload["manual_record_override"] = serde_json::Value::Null;
    let state: SessionState = serde_json::from_value(payload).unwrap();
    assert!(state.manual_record_override.is_none());
    assert!(
        serde_json::to_value(state)
            .unwrap()
            .get("manual_record_override")
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn idle_host_disconnect_restarts_without_waiting_for_another_match() {
    let f = Fixture::new(false);
    f.update_state(|record, _| record.phase = Phase::Recorded);
    PendingMatchRepository::new(&f.worker.path)
        .delete_pending_match(1, f.pending)
        .unwrap();
    *f.port.snapshot_error.lock().unwrap() = Some("GC disconnected".into());
    let before = f.session();
    let (_shutdown, receiver) = tokio::sync::watch::channel(false);

    let result = tokio::time::timeout(
        Duration::from_secs(6),
        f.worker
            .run_connected(&f.port, WorkerContext::new(receiver)),
    )
    .await
    .expect("an idle worker must propagate disconnects to its supervisor");
    assert_eq!(result.unwrap_err(), "GC disconnected");
    assert!(f.port.calls.lock().unwrap().is_empty());
    assert_eq!(f.session().revision, before.revision);
}

#[tokio::test(start_paused = true)]
async fn connected_worker_does_not_refetch_or_archive_recorded_match_replays() {
    let now = chrono::Utc::now().timestamp();
    let f = Fixture::new_at(false, now);
    f.update_state(|record, state| {
        record.phase = Phase::Recorded;
        record.valve_match_id = Some("888".to_owned());
        state.recorded_match_id = Some(123);
        state.replay = Some(ReplayMetadata::Pending);
    });
    PendingMatchRepository::new(&f.worker.path)
        .delete_pending_match(1, f.pending)
        .unwrap();
    let before = f.session();
    let (_shutdown, receiver) = tokio::sync::watch::channel(false);
    let connected = f
        .worker
        .run_connected(&f.port, WorkerContext::new(receiver));
    tokio::pin!(connected);

    // Advance beyond the old archive worker's independent 60-second period.
    // Recorded sessions must neither trigger metadata polls nor mutate their
    // replay retry/archive state while the hosting loop continues running.
    tokio::select! {
        result = &mut connected => panic!("hosting loop stopped unexpectedly: {result:?}"),
        _ = tokio::time::sleep(Duration::from_secs(65)) => {}
    }
    assert!(f.port.calls.lock().unwrap().is_empty());
    assert_eq!(f.session().payload, before.payload);
    assert_eq!(f.session().revision, before.revision);
}

#[test]
fn historical_replay_archive_payload_remains_readable_and_preserved() {
    let f = Fixture::new(false);
    let mut payload = f.session().payload;
    let archive = serde_json::json!({
        "match_id": "888",
        "filename": "888.dem.bz2",
        "bytes": 1024,
        "sha256": "historical-checksum",
        "archived_at": 12345
    });
    payload["archive"] = archive.clone();
    payload["replay"] = serde_json::json!({"Available": {"cluster": 123, "salt": 456}});
    payload["replay_last_attempt"] = 12340.into();
    payload["replay_error"] = "historical error".into();

    let state: SessionState = serde_json::from_value(payload.clone()).unwrap();
    let saved = serde_json::to_value(state).unwrap();
    for key in ["archive", "replay", "replay_last_attempt", "replay_error"] {
        assert_eq!(saved[key], payload[key]);
    }
}

#[tokio::test]
async fn lost_create_reply_is_reconciled_without_second_lobby() {
    let f = Fixture::new(true);
    assert!(f.worker.tick(&f.port, 100).await.is_err());
    f.worker.tick(&f.port, 101).await.unwrap();
    assert_eq!(f.session().lobby_id.as_deref(), Some("777"));
    assert_eq!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|s| *s == "create")
            .count(),
        1
    );
}

#[tokio::test]
async fn complete_workflow_keeps_bets_open_at_launch_and_records_once() {
    let f = Fixture::new(false);
    f.launch().await;
    assert!(f.betting_open(111));
    f.complete(Some("radiant"));
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 1);
    let session = f.session();
    assert_eq!(session.valve_match_id.as_deref(), Some("888"));
    let state: SessionState = serde_json::from_value(session.payload).unwrap();
    assert_eq!(state.server_id, Some(999));
    f.worker.tick(&f.port, 155).await.unwrap();
    assert_eq!(f.session().phase, Phase::Finishing);
    f.worker.tick(&f.port, 160).await.unwrap();
    assert_eq!(f.session().phase, Phase::Recorded);
    f.worker.tick(&f.port, 165).await.unwrap();
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn gameplay_start_is_marked_only_at_playable_pregame_and_never_closes_betting() {
    let f = Fixture::new(false);
    f.launch().await;
    // Loading, hero selection, strategy, showcase and unknown states are not
    // gameplay.
    for (index, state) in [
        Some(1),
        Some(2),
        Some(3),
        Some(10),
        Some(8),
        Some(12),
        None,
        Some(99),
    ]
    .into_iter()
    .enumerate()
    {
        let now = 150 + index as i64 * 30;
        f.running(state);
        f.worker.tick(&f.port, now).await.unwrap();
        assert!(
            !f.state().betting_closed,
            "state {state:?} was read as gameplay"
        );
    }
    f.running(Some(4));
    f.worker.tick(&f.port, 400).await.unwrap();
    assert!(f.state().betting_closed);
    // The fixed deadline of 1000 alone decides wagers.
    assert!(f.betting_open(999));
    assert!(!f.betting_open(1000));
    // A stale phase update and a process-style reload cannot unmark it.
    f.running(Some(3));
    f.worker.tick(&f.port, 430).await.unwrap();
    assert!(f.state().betting_closed);
}

#[tokio::test]
async fn admin_extension_survives_gameplay_updates_and_expires_without_the_host() {
    let f = Fixture::new(false);
    f.launch().await;
    let repository = PendingMatchRepository::new(&f.worker.path);
    let extension = repository
        .extend_betting_atomic(1, f.pending, 1100, 600)
        .unwrap();
    f.running(Some(4));
    f.worker.tick(&f.port, 1200).await.unwrap();
    assert!(f.betting_open(1200));
    assert!(
        f.worker
            .match_status_summary(&f.session(), 1200)
            .await
            .unwrap()
            .contains(&format!("open until <t:{}:R>", extension.new_lock_until))
    );
    // Each tick reloads the persisted session, as recovery after restart does.
    for now in [1230, 1260] {
        f.worker.tick(&f.port, now).await.unwrap();
        assert!(f.betting_open(now));
    }
    assert!(f.betting_open(extension.new_lock_until - 1));
    assert!(!f.betting_open(extension.new_lock_until));
    assert_eq!(
        f.worker
            .match_status_summary(&f.session(), extension.new_lock_until)
            .await
            .unwrap(),
        "Betting is closed."
    );
    let reopened = repository
        .extend_betting_atomic(1, f.pending, 1800, 300)
        .unwrap();
    f.worker.tick(&f.port, 1830).await.unwrap();
    assert!(f.betting_open(1830));
    assert!(!f.betting_open(reopened.new_lock_until));
}

#[tokio::test]
async fn spectator_game_state_can_confirm_gameplay_without_a_gc_game_phase() {
    let mut f = Fixture::new(false);
    let token = "observer-test-token-at-least-32-bytes";
    f.worker.config.gsi_token = Some(crate::Secret::new(token.into()));
    f.worker.live = crate::dota_live::DotaLiveFeed::new(&f.worker.config).unwrap();
    f.launch().await;
    f.running(None);
    f.worker.tick(&f.port, 150).await.unwrap();
    assert!(f.betting_open(150));
    let sample = |phase: &str| {
        serde_json::json!({
            "auth": {"token": token},
            "map": {"matchid": "888", "game_state": phase},
            "allplayers": {"1": {"steamid": "1"}}
        })
    };
    f.worker
        .live
        .ingest_gsi(sample("DOTA_GAMERULES_STATE_HERO_SELECTION"), 151)
        .unwrap();
    f.worker.tick(&f.port, 155).await.unwrap();
    assert!(f.betting_open(155));
    assert!(f.worker.live.snapshot(1, f.pending).is_none());

    f.worker
        .live
        .ingest_gsi(sample("DOTA_GAMERULES_STATE_PRE_GAME"), 156)
        .unwrap();
    assert!(f.worker.live.snapshot(1, f.pending).is_none());
    *f.port.snapshot_error.lock().unwrap() = Some("GC offline".into());
    assert_eq!(f.worker.tick(&f.port, 160).await.unwrap_err(), "GC offline");
    assert!(f.state().betting_closed);
    // A lost coordinator and a started game both leave the timed window
    // alone, and live details stay private while it is open.
    assert!(f.betting_open(160));
    assert!(f.worker.live.snapshot(1, f.pending).is_none());
    assert_eq!(
        f.worker.tick(&f.port, 1000).await.unwrap_err(),
        "GC offline"
    );
    assert!(f.worker.live.snapshot(1, f.pending).is_some());
}

#[tokio::test]
async fn valve_game_clock_confirms_gameplay_without_gc_phase_or_gsi() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let players = |ids: std::ops::RangeInclusive<u32>| {
        ids.map(|id| {
            serde_json::json!({
                "account_id": id,
                "hero_id": id,
                "kills": 0,
                "deaths": 0
            })
        })
        .collect::<Vec<_>>()
    };
    let body = serde_json::json!({
        "match_id": 888,
        "scoreboard": {
            "duration": 91.75,
            "radiant": {"score": 0, "players": players(1..=5)},
            "dire": {"score": 0, "players": players(6..=10)}
        }
    })
    .to_string();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 4096];
        let length = socket.read(&mut request).await.unwrap();
        let request = String::from_utf8_lossy(&request[..length]);
        assert!(request.contains("/IDOTA2MatchStats_570/GetRealtimeStats/"));
        assert!(request.contains("server_steam_id=999"));
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        // A scoreboard without positions also checks the independent map feed.
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 4096];
        let length = socket.read(&mut request).await.unwrap();
        assert!(String::from_utf8_lossy(&request[..length]).contains("GetLiveLeagueGames"));
        socket
            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    });
    let mut f = Fixture::new(false);
    f.worker.config.web_api_key = Some(crate::Secret::new("fixture-api-key".into()));
    assert!(f.worker.config.gsi_token.is_none());
    f.worker.live = crate::dota_live::DotaLiveFeed::new_with_upstream_base(
        &f.worker.config,
        format!("http://{address}"),
    )
    .unwrap();
    f.launch().await;
    f.running(None);
    f.worker.tick(&f.port, 150).await.unwrap();
    assert!(f.betting_open(150));
    assert!(!f.worker.live.gameplay_started(1, f.pending, 888));

    tokio::time::timeout(Duration::from_secs(5), f.worker.live.poll_once())
        .await
        .unwrap();
    server.await.unwrap();
    assert!(f.worker.live.gameplay_started(1, f.pending, 888));
    // Start evidence stays private until the host records it and the timed
    // betting window has run out.
    assert!(f.worker.live.snapshot(1, f.pending).is_none());

    *f.port.snapshot_error.lock().unwrap() = Some("GC offline".into());
    assert_eq!(f.worker.tick(&f.port, 160).await.unwrap_err(), "GC offline");
    assert!(f.betting_open(160));
    assert!(f.state().betting_closed);
    assert!(f.worker.live.snapshot(1, f.pending).is_none());
    assert_eq!(
        f.worker.tick(&f.port, 1000).await.unwrap_err(),
        "GC offline"
    );
    let snapshot = f.worker.live.snapshot(1, f.pending).unwrap();
    assert_eq!(snapshot.match_id, 888);
    assert_eq!(snapshot.game_time_seconds, Some(91));
}

#[tokio::test]
async fn gameplay_confirmation_is_recorded_even_when_gc_lobby_stage_lags() {
    for stage in [LobbyStage::Gathering, LobbyStage::Allocating] {
        for spectator in [false, true] {
            let mut f = Fixture::new(false);
            let token = "observer-test-token-at-least-32-bytes";
            f.worker.config.gsi_token = Some(crate::Secret::new(token.into()));
            f.worker.live = crate::dota_live::DotaLiveFeed::new(&f.worker.config).unwrap();
            f.launch().await;
            f.running(None);
            f.port.lobby.lock().unwrap().as_mut().unwrap().stage = stage;
            f.worker.tick(&f.port, 150).await.unwrap();
            assert!(f.betting_open(150));

            if spectator {
                f.worker.live.ingest_gsi(serde_json::json!({
                    "auth": {"token": token},
                    "map": {"matchid": "888", "game_state": "DOTA_GAMERULES_STATE_PRE_GAME"},
                    "allplayers": {"1": {"steamid": "1"}}
                }), 151).unwrap();
                assert!(f.worker.live.snapshot(1, f.pending).is_none());
            } else {
                f.port.lobby.lock().unwrap().as_mut().unwrap().game_state = Some(4);
            }
            f.worker.tick(&f.port, 155).await.unwrap();
            assert!(
                f.state().betting_closed,
                "stage {stage:?}, spectator {spectator}"
            );
            assert!(f.betting_open(155));
            assert_eq!(
                f.port
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|call| call.as_str() == "launch")
                    .count(),
                1
            );
        }
    }
}

#[tokio::test]
async fn prelaunch_cancellation_restores_the_original_betting_deadline() {
    let f = Fixture::new(false);
    f.worker.tick(&f.port, 100).await.unwrap();
    assert!(!f.betting_open(1100));
    f.update_state(|_, state| state.cancel_requested = true);
    f.worker.tick(&f.port, 121).await.unwrap();
    f.worker.tick(&f.port, 122).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);
    assert!(f.betting_open(999));
    assert!(!f.betting_open(1000));
}

#[tokio::test]
async fn queued_game_keeps_its_timed_window_while_the_host_is_busy() {
    let f = Fixture::new(false);
    cama_domain::guild_config::GuildConfigStore::set_league_id(
        &GuildConfigRepository::new(&f.worker.path, false),
        1,
        123,
    )
    .unwrap();
    let links = OpenDotaPlayerRepository::new(&f.worker.path);
    for account in 11..=20 {
        links.add_steam_id(account, account, true, 100).unwrap();
    }
    let pending_repo = PendingMatchRepository::new(&f.worker.path);
    let queued = pending_repo
        .create_pending_match(
            1,
            &cama_db::match_runtime::PendingMatchState {
                radiant_team_ids: (11..=15).collect(),
                dire_team_ids: (16..=20).collect(),
                shuffle_timestamp: Some(101),
                bet_lock_until: Some(200),
                ..Default::default()
            },
        )
        .unwrap();
    f.worker.tick(&f.port, 100).await.unwrap();
    let queued = pending_repo
        .pending_match(1, queued.pending_match_id)
        .unwrap()
        .unwrap();
    assert!(queued.state.betting_open(199));
    assert!(!queued.state.betting_open(200));
    assert!(
        DotaSessionRepository::new(&f.worker.path)
            .session(1, queued.pending_match_id)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| *call == "create")
            .count(),
        1
    );
}

#[tokio::test]
async fn gameplay_is_still_recorded_while_hosting_needs_operator_review() {
    let f = Fixture::new(false);
    f.launch().await;
    f.running(Some(2));
    f.worker.tick(&f.port, 150).await.unwrap();
    assert!(f.betting_open(150));
    f.update_state(|record, _| record.phase = Phase::NeedsReview);
    f.running(Some(4));
    f.worker.tick(&f.port, 160).await.unwrap();
    assert!(f.state().betting_closed);
    assert!(f.betting_open(160));
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn restart_restores_live_match_from_saved_ids_without_a_lobby() {
    let f = Fixture::new(false);
    f.launch().await;
    {
        let mut lobby = f.port.lobby.lock().unwrap();
        let lobby = lobby.as_mut().unwrap();
        lobby.stage = LobbyStage::Running;
        lobby.game_state = Some(4);
        lobby.match_id = Some(888);
        lobby.server_id = Some(999);
    }
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.session().last_error.as_deref(), Some("unavailable"));
    assert_eq!(f.session().phase, Phase::Running);

    // A new process has no live cache. Its GC may no longer have the lobby,
    // while Valve has not published completed match details yet. Live
    // details are shown once the timed betting window (1000) has run out.
    *f.port.lobby.lock().unwrap() = None;
    let mut config = f.worker.config.clone();
    config.gsi_token = Some(crate::Secret::new(
        "restart-test-token-at-least-32-bytes".into(),
    ));
    let live = crate::dota_live::DotaLiveFeed::new(&config).unwrap();
    let restarted = DotaHostWorker::new(
        &f.worker.path,
        config,
        f.recorder.clone(),
        Arc::new(crate::SerenityDiscordTransport::default()),
        live.clone(),
    );
    restarted.tick(&f.port, 1000).await.unwrap();
    live.ingest_gsi(
        serde_json::json!({
            "auth": {"token": "restart-test-token-at-least-32-bytes"},
            "map": {"matchid": "888", "game_time": 120},
            "allplayers": {"1": {"steamid": "1", "kills": 2}}
        }),
        180,
    )
    .unwrap();
    let snapshot = live.snapshot(1, f.pending).unwrap();
    assert_eq!(snapshot.match_id, 888);
    assert_eq!(snapshot.game_time_seconds, Some(120));
    // The session saved enum 2 (120 seconds), even though the new deployment
    // configuration defaults to enum 3 (300 seconds).
    assert_eq!(snapshot.delay_seconds, Some(120));
    let state: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert_eq!(state.server_id, Some(999));
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn public_lobby_keeps_spectators_and_unassigned_outsiders_but_cleans_teams() {
    let f = Fixture::new(false);
    // The first tick creates the public lobby from the persisted settings.
    f.worker.tick(&f.port, 100).await.unwrap();
    {
        let mut lobby = f.port.lobby.lock().unwrap();
        let lobby = lobby.as_mut().unwrap();
        assert_eq!(lobby.visibility, 0);
        // Side=None covers both an actual spectator and a player sitting in
        // the unassigned pool in the GC snapshot.
        lobby.members.push(LobbySeat {
            account_id: 20,
            side: None,
            slot: 10,
        });
        lobby.members.push(LobbySeat {
            account_id: 21,
            side: None,
            slot: 11,
        });
        // Player 1 is shuffled to Radiant but has selected Dire. Account 22
        // is an outsider occupying a playable team seat.
        lobby
            .members
            .iter_mut()
            .find(|member| member.account_id == 1)
            .unwrap()
            .side = Some(Side::Dire);
        lobby.members.push(LobbySeat {
            account_id: 22,
            side: Some(Side::Radiant),
            slot: 0,
        });
    }

    // The host kicks the outsider from the lobby and returns the wrong-side
    // shuffled player to the pool. It must wait for the player to reseat.
    f.worker.tick(&f.port, 101).await.unwrap();
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "launch")
    );
    assert!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "kick:22")
    );
    assert!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "pool:1")
    );
    {
        let lobby = f.port.lobby.lock().unwrap();
        let lobby = lobby.as_ref().unwrap();
        assert!(!lobby.members.iter().any(|member| member.account_id == 22));
        assert!(
            lobby
                .members
                .iter()
                .any(|member| member.account_id == 20 && member.side.is_none())
        );
        assert!(
            lobby
                .members
                .iter()
                .any(|member| member.account_id == 21 && member.side.is_none())
        );
        assert!(
            lobby
                .members
                .iter()
                .any(|member| member.account_id == 1 && member.side.is_none())
        );
    }

    // Once the shuffled player selects the assigned side, the ten correct
    // seats launch on this next tick; no stability delay is required.
    f.port
        .lobby
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .members
        .iter_mut()
        .find(|member| member.account_id == 1)
        .unwrap()
        .side = Some(Side::Radiant);
    f.worker.tick(&f.port, 102).await.unwrap();
    assert_eq!(f.session().phase, Phase::Launching);
    assert_eq!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| *call == "launch")
            .count(),
        1
    );
    let lobby = f.port.lobby.lock().unwrap();
    let lobby = lobby.as_ref().unwrap();
    assert_eq!(lobby.stage, LobbyStage::Allocating);
    assert!(
        lobby
            .members
            .iter()
            .any(|member| member.account_id == 20 && member.side.is_none())
    );
    assert!(
        lobby
            .members
            .iter()
            .any(|member| member.account_id == 21 && member.side.is_none())
    );
}

#[tokio::test]
async fn discovery_persists_public_lobby_settings() {
    let mut f = Fixture::new(false);
    // Fixture::new normally preclaims a session so individual lifecycle
    // tests can start at a known phase. Remove that row and seed the same
    // prerequisites the production discovery path reads.
    rusqlite::Connection::open(&f.worker.path)
        .unwrap()
        .execute(
            "DELETE FROM dota_sessions WHERE guild_id=?1 AND pending_match_id=?2",
            rusqlite::params![1, f.pending],
        )
        .unwrap();
    cama_domain::guild_config::GuildConfigStore::set_league_id(
        &GuildConfigRepository::new(&f.worker.path, false),
        1,
        123,
    )
    .unwrap();
    let links = OpenDotaPlayerRepository::new(&f.worker.path);
    for account in 1..=10 {
        links.add_steam_id(account, account, true, 100).unwrap();
    }

    let pending = PendingMatchRepository::new(&f.worker.path);
    let state = pending.pending_match(1, f.pending).unwrap().unwrap().state;
    pending.delete_pending_match(1, f.pending).unwrap();
    pending
        .configure_dota_host_routing(Some(cama_db::match_runtime::DotaHostRouting {
            account_key: "99".into(),
            guild_ids: vec![1],
        }))
        .unwrap();
    f.pending = pending
        .create_pending_match(1, &state)
        .unwrap()
        .pending_match_id;
    f.port.pending = f.pending;

    f.worker.tick(&f.port, 100).await.unwrap();
    let state: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert_eq!(state.settings.password, "");
    assert_eq!(state.settings.name, format!("Cama #{}", f.pending));
    assert_eq!(state.settings.visibility, 0);
    assert_eq!(state.settings.server_region, 27);
    let lobby = f.port.lobby.lock().unwrap();
    let lobby = lobby.as_ref().unwrap();
    assert_eq!(lobby.visibility, 0);
    assert_eq!(lobby.name, format!("Cama #{}", f.pending));
    assert_eq!(lobby.server_region, 27);
}

#[tokio::test]
async fn missing_winner_never_becomes_a_dire_win() {
    let f = Fixture::new(false);
    f.launch().await;
    f.complete(None);
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn verified_postgame_lobby_records_when_match_details_are_delayed() {
    let f = Fixture::new(false);
    f.launch().await;
    f.complete(Some("radiant"));
    *f.port.details.lock().unwrap() = None;
    f.port.lobby.lock().unwrap().as_mut().unwrap().winner = Some("radiant".to_owned());
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn disappeared_lobby_after_launch_is_not_recreated() {
    let f = Fixture::new(false);
    f.launch().await;
    *f.port.lobby.lock().unwrap() = None;
    f.worker.tick(&f.port, 120).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert_eq!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|s| *s == "create")
            .count(),
        1
    );
}

#[tokio::test]
async fn mismatched_league_or_roster_never_launches() {
    let f = Fixture::new(false);
    f.worker.tick(&f.port, 100).await.unwrap();
    f.port.lobby.lock().unwrap().as_mut().unwrap().league_id = 999;
    f.worker.tick(&f.port, 101).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(!f.port.calls.lock().unwrap().iter().any(|s| s == "launch"));
}

#[tokio::test]
async fn unavailable_coordinator_before_create_retries_without_ambiguous_intent() {
    let f = Fixture::new(false);
    *f.port.prepare_create_error.lock().unwrap() = Some("GC session unavailable".into());
    for now in [100, 150, 200] {
        assert_eq!(
            f.worker.tick(&f.port, now).await.unwrap_err(),
            "GC session unavailable"
        );
        let record = f.session();
        let state: SessionState = serde_json::from_value(record.payload).unwrap();
        assert_eq!(state.create_requested_at, None);
        assert_ne!(record.phase, Phase::NeedsReview);
        assert!(f.port.calls.lock().unwrap().is_empty());
    }

    // A recovered connection may now create and invite normally, even after
    // the old 90-second ambiguous-creation deadline would have elapsed.
    *f.port.prepare_create_error.lock().unwrap() = None;
    f.worker.tick(&f.port, 205).await.unwrap();
    f.port
        .lobby
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .members
        .clear();
    f.worker.tick(&f.port, 210).await.unwrap();
    assert_eq!(f.session().phase, Phase::Gathering);
    let calls = f.port.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|call| *call == "create").count(), 1);
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.starts_with("invite:"))
            .count(),
        10
    );
}

#[tokio::test]
async fn manual_handoff_during_coordinator_preflight_prevents_creation() {
    let f = Fixture::new(false);
    f.port.manual_during_prepare.store(true, Ordering::SeqCst);
    assert!(f.worker.tick(&f.port, 100).await.is_err());
    assert!(f.port.calls.lock().unwrap().is_empty());
    let state: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert_eq!(state.create_requested_at, None);
    f.worker.tick(&f.port, 105).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);
}

#[tokio::test]
async fn concurrent_operator_command_retries_without_restarting_the_transport() {
    let f = Fixture::new(false);
    f.port.manual_during_prepare.store(true, Ordering::SeqCst);
    // The tick itself stops at its stale save, before creating anything ...
    f.worker.run_once(&f.port, 100).await.unwrap();
    assert!(f.port.calls.lock().unwrap().is_empty());
    assert_eq!(f.state().create_requested_at, None);
    // ... and the next iteration honours the newer revision.
    f.worker.run_once(&f.port, 105).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);

    // Real failures still restart the worker.
    *f.port.snapshot_error.lock().unwrap() = Some("GC disconnected".into());
    assert!(f.worker.run_once(&f.port, 110).await.is_err());
}

#[tokio::test]
async fn real_lobby_preview_preflight_failure_does_not_save_creation_intent() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    *f.port.prepare_create_error.lock().unwrap() = Some("GC session unavailable".into());
    for now in [100, 140] {
        assert!(f.worker.tick(&f.port, now).await.is_err());
        let record = f.session();
        let state: SessionState = serde_json::from_value(record.payload).unwrap();
        assert_eq!(state.create_requested_at, None);
        assert_ne!(record.phase, Phase::NeedsReview);
    }
    assert!(f.port.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn coordinator_preflight_does_not_resume_a_reviewed_manual_replacement() {
    let f = Fixture::new(false);
    f.update_state(|record, state| {
        record.phase = Phase::NeedsReview;
        state.create_requested_at = Some(100);
    });
    f.worker.tick(&f.port, 200).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(f.port.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn delayed_create_cache_never_authorizes_a_second_request() {
    let f = Fixture::new(true);
    assert!(f.worker.tick(&f.port, 100).await.is_err());
    *f.port.lobby.lock().unwrap() = None;
    f.worker.tick(&f.port, 110).await.unwrap();
    f.worker.tick(&f.port, 191).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert_eq!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|s| *s == "create")
            .count(),
        1
    );
}

#[tokio::test]
async fn cancel_preserves_launch_intent_and_unrecorded_postgame_evidence() {
    for postgame in [false, true] {
        let f = Fixture::new(false);
        f.launch().await;
        if postgame {
            f.complete(Some("radiant"));
        } else {
            // A lost launch acknowledgement can leave the lobby looking
            // unstarted until its next GC update arrives.
            f.port.lobby.lock().unwrap().as_mut().unwrap().stage = LobbyStage::Gathering;
        }
        f.update_state(|_, state| state.cancel_requested = true);
        f.worker.tick(&f.port, 150).await.unwrap();
        assert_eq!(f.session().phase, Phase::NeedsReview);
        assert!(!f.port.calls.lock().unwrap().iter().any(|s| s == "destroy"));
        assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn cancel_cannot_release_a_disappeared_started_match() {
    let f = Fixture::new(false);
    f.launch().await;
    f.update_state(|record, state| {
        record.phase = Phase::Running;
        record.valve_match_id = Some("888".into());
        state.cancel_requested = true;
    });
    *f.port.lobby.lock().unwrap() = None;
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
}

#[tokio::test]
async fn resume_clears_an_old_cancel_request() {
    let f = Fixture::new(false);
    f.worker.tick(&f.port, 100).await.unwrap();
    f.update_state(|record, state| {
        record.phase = Phase::NeedsReview;
        state.cancel_requested = true;
        state.resume_requested = true;
    });
    f.worker.tick(&f.port, 150).await.unwrap();
    assert!(!f.port.calls.lock().unwrap().iter().any(|s| s == "destroy"));
    let state: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert!(!state.cancel_requested);
}

#[tokio::test]
async fn unfinished_details_after_postgame_wait_for_the_verified_result() {
    let f = Fixture::new(false);
    f.launch().await;
    f.complete(None);
    {
        let mut details = f.port.details.lock().unwrap();
        let details = details.as_mut().unwrap();
        details.finished = false;
        details.players.clear();
    }
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.session().phase, Phase::Finishing);
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
    f.complete(Some("dire"));
    f.worker.tick(&f.port, 181).await.unwrap();
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn transient_settlement_failure_retries_after_restart() {
    let f = Fixture::new(false);
    f.recorder.failures.store(1, Ordering::SeqCst);
    f.launch().await;
    f.complete(Some("radiant"));
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.session().phase, Phase::Finishing);
    let state: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert_eq!(state.recording_failures, 1);
    // Every tick reloads durable state, as a restarted worker would.
    f.worker.tick(&f.port, 160).await.unwrap();
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 1);
    f.worker.tick(&f.port, 181).await.unwrap();
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 2);
    assert!(
        serde_json::from_value::<SessionState>(f.session().payload)
            .unwrap()
            .recorded_match_id
            .is_some()
    );
}

#[tokio::test]
async fn manual_abort_after_launch_preserves_the_game_for_review() {
    let f = Fixture::new(false);
    f.launch().await;
    PendingMatchRepository::new(&f.worker.path)
        .delete_pending_match(1, f.pending)
        .unwrap();
    f.complete(Some("radiant"));
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
    assert!(!f.port.calls.lock().unwrap().iter().any(|s| s == "destroy"));
}

#[tokio::test]
async fn abort_before_observed_gameplay_is_reviewed_instead_of_failing_every_tick() {
    let f = Fixture::new(false);
    f.launch().await;
    // Players abort during the draft; the game then starts before the next tick.
    PendingMatchRepository::new(&f.worker.path)
        .delete_pending_match(1, f.pending)
        .unwrap();
    f.running(Some(5));
    f.port
        .lobby
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .launch_history
        .gameplay_observed = true;

    f.worker.tick(&f.port, 150).await.unwrap();
    assert!(f.state().betting_closed);
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(
        f.session()
            .last_error
            .unwrap_or_default()
            .contains("removed without a recorded result")
    );
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
    assert!(!f.port.calls.lock().unwrap().iter().any(|s| s == "destroy"));
}

#[tokio::test]
async fn lost_launch_is_reviewed_even_if_a_player_leaves_before_allocation() {
    let f = Fixture::new(false);
    f.worker.tick(&f.port, 100).await.unwrap();
    f.worker.tick(&f.port, 101).await.unwrap();
    assert!(f.state().allocation_observed_at.is_none());
    {
        let mut lobby = f.port.lobby.lock().unwrap();
        let lobby = lobby.as_mut().unwrap();
        lobby.stage = LobbyStage::Gathering;
        lobby.members.pop();
    }
    f.worker.tick(&f.port, 202).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert_eq!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|s| *s == "launch")
            .count(),
        1
    );
}

#[derive(Default)]
struct TestDiscord {
    failures: AtomicUsize,
    archived: AtomicBool,
    archived_attempts: AtomicUsize,
    sent: Mutex<Vec<(u64, DiscordMessage)>>,
}

#[test]
fn hosting_status_nonce_fits_discord_limit_and_keeps_session_identity() {
    let key = status_delivery_key(1457875036378763460, 2);
    assert_eq!(key.len(), 25);
    assert_eq!(key, status_delivery_key(1457875036378763460, 2));
    assert_ne!(key, status_delivery_key(1457875036378763460, 3));
    assert_ne!(key, status_delivery_key(1457875036378763461, 2));
    assert_eq!(status_delivery_key(i64::MAX, i64::MAX).len(), 25);
}

#[async_trait]
impl DiscordTransport for TestDiscord {
    async fn send_message_with_delivery_key(
        &self,
        channel_id: u64,
        delivery_key: &str,
        message: DiscordMessage,
    ) -> Result<crate::discord_transport::DiscordMessageReceipt, String> {
        assert!(delivery_key.len() <= 25, "Discord rejects overlong nonces");
        self.send_message(channel_id, message).await
    }

    async fn fetch_message(
        &self,
        _channel_id: u64,
        _message_id: u64,
    ) -> Result<Option<crate::discord_transport::DiscordMessageSnapshot>, String> {
        Ok(None)
    }

    async fn send_message(
        &self,
        channel_id: u64,
        message: DiscordMessage,
    ) -> Result<crate::discord_transport::DiscordMessageReceipt, String> {
        if self.archived.load(Ordering::SeqCst) {
            self.archived_attempts.fetch_add(1, Ordering::SeqCst);
            return Err("Thread is archived".into());
        }
        if self
            .failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err("Discord unavailable".into());
        }
        self.sent
            .lock()
            .expect("publication capture")
            .push((channel_id, message));
        Ok(crate::discord_transport::DiscordMessageReceipt {
            channel_id,
            message_id: 1,
            jump_url: "https://discord.invalid/publication".to_owned(),
        })
    }

    async fn edit_message(
        &self,
        channel_id: u64,
        _message_id: u64,
        message: DiscordMessage,
    ) -> Result<(), String> {
        if self.archived.load(Ordering::SeqCst) {
            self.archived_attempts.fetch_add(1, Ordering::SeqCst);
            return Err("Thread is archived".into());
        }
        if self
            .failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err("Discord unavailable".into());
        }
        self.sent.lock().unwrap().push((channel_id, message));
        Ok(())
    }

    async fn delete_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
        Ok(())
    }

    async fn create_public_thread(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _name: &str,
    ) -> Result<u64, String> {
        Ok(1)
    }

    async fn pin_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
        Ok(())
    }

    async fn archive_thread(
        &self,
        _thread_id: u64,
        _name: &str,
        _locked: bool,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn add_reaction(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _emoji: &crate::discord_transport::DiscordEmoji,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn remove_reaction(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _emoji: &crate::discord_transport::DiscordEmoji,
        _user_id: u64,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn clear_reaction(
        &self,
        _channel_id: u64,
        _message_id: u64,
        _emoji: &crate::discord_transport::DiscordEmoji,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn unpin_message(&self, _channel_id: u64, _message_id: u64) -> Result<(), String> {
        Ok(())
    }

    async fn send_direct_message(
        &self,
        _user_id: u64,
        _message: DiscordMessage,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn guild_member(
        &self,
        _guild_id: u64,
        _user_id: u64,
    ) -> Result<Option<crate::discord_transport::DiscordGuildMemberSnapshot>, String> {
        Ok(None)
    }
}

#[tokio::test]
async fn coordinator_statistics_survive_a_recording_retry_with_sparse_details() {
    let f = Fixture::new(false);
    f.launch().await;
    f.complete(Some("radiant"));
    let statistics =
        serde_json::json!({"match_id":888,"radiant_win":true,"duration":1800,"players":[]});
    f.port
        .details
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .postgame_statistics = Some(statistics.clone());
    f.recorder.failures.store(1, Ordering::SeqCst);
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 1);
    let state: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert_eq!(state.postgame_statistics, Some(statistics.clone()));
    // The next GC result still proves the winner but omits postgame stats.
    f.port
        .details
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .postgame_statistics = None;
    f.worker.tick(&f.port, 181).await.unwrap();
    assert_eq!(*f.recorder.statistics.lock().unwrap(), Some(statistics));
}

#[tokio::test]
async fn final_snapshot_failure_never_persists_launch_intent() {
    let f = Fixture::new(false);
    f.worker.tick(&f.port, 100).await.unwrap();
    f.port.fail_snapshot_at.store(
        f.port.snapshot_calls.load(Ordering::SeqCst) + 3,
        Ordering::SeqCst,
    );
    assert_eq!(
        f.worker.tick(&f.port, 120).await.unwrap_err(),
        "final snapshot failed"
    );
    let saved: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert!(saved.launch_requested_at.is_none());
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "launch")
    );
    f.worker.tick(&f.port, 125).await.unwrap();
    assert!(
        f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "launch")
    );
}

#[tokio::test]
async fn withdrawn_allowlist_pauses_prelaunch_actions_but_retains_account() {
    let mut f = Fixture::new(false);
    f.worker.config.guild_ids.clear();
    f.worker.tick(&f.port, 100).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(f.port.calls.lock().unwrap().is_empty());
    assert_eq!(
        DotaSessionRepository::new(&f.worker.path)
            .active_sessions()
            .unwrap()
            .len(),
        1
    );
    guild_operator_command(f.worker.path.clone(), "cancel", 1, Some(f.pending))
        .await
        .unwrap();
    f.worker.tick(&f.port, 110).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);
    assert!(
        PendingMatchRepository::new(&f.worker.path)
            .pending_match(1, f.pending)
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn coordinator_disconnect_leaves_bets_open_and_review_propagates_reconnect_error() {
    let f = Fixture::new(false);
    f.launch().await;
    assert!(f.betting_open(120));
    *f.port.snapshot_error.lock().unwrap() = Some("GC disconnected".into());
    assert_eq!(
        f.worker.tick(&f.port, 120).await.unwrap_err(),
        "GC disconnected"
    );
    assert!(f.betting_open(120));
    f.update_state(|record, _| {
        record.phase = Phase::NeedsReview;
        record.valve_match_id = Some("888".into());
    });
    assert_eq!(
        f.worker.tick(&f.port, 125).await.unwrap_err(),
        "GC disconnected"
    );
    assert!(f.betting_open(125));
}

#[tokio::test]
async fn operator_void_resolves_aborted_launched_match_and_releases_account() {
    let f = Fixture::new(false);
    f.launch().await;
    PendingMatchRepository::new(&f.worker.path)
        .delete_pending_match(1, f.pending)
        .unwrap();
    f.complete(None);
    f.worker.tick(&f.port, 150).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(
        guild_resolution_command(
            f.worker.path.clone(),
            2,
            f.pending,
            42,
            "void".into(),
            888,
            "Abandoned".into()
        )
        .await
        .is_err()
    );
    assert!(
        guild_resolution_command(
            f.worker.path.clone(),
            1,
            f.pending,
            42,
            "void".into(),
            889,
            "Abandoned".into()
        )
        .await
        .is_err()
    );
    guild_resolution_command(
        f.worker.path.clone(),
        1,
        f.pending,
        42,
        "void".into(),
        888,
        "Confirmed abandoned match".into(),
    )
    .await
    .unwrap();
    f.worker.tick(&f.port, 160).await.unwrap();
    assert!(
        f.session().phase.is_active(),
        "retain reservation until GC confirms removal"
    );
    f.worker.tick(&f.port, 165).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);
    assert!(
        DotaSessionRepository::new(&f.worker.path)
            .active_sessions()
            .unwrap()
            .is_empty()
    );
    let saved: SessionState = serde_json::from_value(f.session().payload).unwrap();
    let audit = saved.resolution.unwrap();
    assert_eq!(audit.actor_id, 42);
    assert_eq!(audit.reason, "Confirmed abandoned match");
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn operator_void_never_destroys_running_or_foreign_lobby() {
    let f = Fixture::new(false);
    f.launch().await;
    f.running(Some(5));
    f.worker.tick(&f.port, 150).await.unwrap();
    guild_resolution_command(
        f.worker.path.clone(),
        1,
        f.pending,
        42,
        "void".into(),
        888,
        "Remake requested".into(),
    )
    .await
    .unwrap();
    f.worker.tick(&f.port, 160).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(
        PendingMatchRepository::new(&f.worker.path)
            .pending_match(1, f.pending)
            .unwrap()
            .is_some()
    );
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "destroy")
    );
    f.complete(None);
    f.port
        .lobby
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .owner_account_id = 123;
    f.worker.tick(&f.port, 165).await.unwrap();
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "destroy")
    );
}

#[tokio::test]
async fn operator_can_resolve_stale_running_cache_with_complete_valve_end_evidence() {
    let f = Fixture::new(false);
    f.launch().await;
    use cama_db::betting_service_repository::{BettingServiceRepository, PlaceBetRequest};
    let connection = rusqlite::Connection::open(&f.worker.path).unwrap();
    connection.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    connection.execute("INSERT INTO players(discord_id,guild_id,discord_username,jopacoin_balance) VALUES(33,1,'viewer',200)", []).unwrap();
    BettingServiceRepository::new(&f.worker.path)
        .place_bet_atomic(PlaceBetRequest {
            guild_id: Some(1),
            pending_match_id: f.pending,
            discord_id: 33,
            team: cama_db::dota_bet_seed_repository::BettingTeam::Radiant,
            amount: 30,
            bet_time: 115,
            leverage: 1,
            max_debt: 0,
            is_blind: false,
            odds_at_placement: None,
        })
        .unwrap();
    f.running(Some(5));
    f.worker.tick(&f.port, 150).await.unwrap();
    guild_resolution_command(
        f.worker.path.clone(),
        1,
        f.pending,
        42,
        "void".into(),
        888,
        "Abandoned after server finished".into(),
    )
    .await
    .unwrap();
    f.complete(None);
    f.port.lobby.lock().unwrap().as_mut().unwrap().stage = LobbyStage::Running;
    f.port.observation_stale.store(true, Ordering::SeqCst);
    assert!(
        f.worker
            .tick(&f.port, 155)
            .await
            .unwrap_err()
            .contains("refreshing stale GC ownership")
    );
    assert!(
        PendingMatchRepository::new(&f.worker.path)
            .pending_match(1, f.pending)
            .unwrap()
            .is_some()
    );
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "destroy")
    );
    f.port.observation_stale.store(false, Ordering::SeqCst);
    f.worker.tick(&f.port, 160).await.unwrap();
    assert!(
        PendingMatchRepository::new(&f.worker.path)
            .pending_match(1, f.pending)
            .unwrap()
            .is_none()
    );
    f.worker.tick(&f.port, 165).await.unwrap();
    assert_eq!(f.session().phase, Phase::Cancelled);
    let balance: i64 = connection
        .query_row(
            "SELECT jopacoin_balance FROM players WHERE discord_id=33 AND guild_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(balance, 200, "operator resolution refunded the exact stake");
    assert!(
        BettingServiceRepository::new(&f.worker.path)
            .get_pending_bets(Some(1), None, 0, Some(f.pending))
            .unwrap()
            .is_empty()
    );
    let state = f.state();
    let status = format!(
        "{}\n{}",
        state.last_message,
        state.pending_status.unwrap_or_default()
    );
    assert!(
        status.contains("Operator Unknown player: Abandoned after server finished"),
        "{status}"
    );
    assert!(!status.contains("<@"), "{status}");
}

#[tokio::test]
async fn review_status_ignores_throttle_and_terminal_failure_retries_after_restart() {
    let mut f = Fixture::new(false);
    let discord = Arc::new(TestDiscord::default());
    f.worker.discord = discord.clone();
    f.update_state(|_, state| {
        state.channel_id = Some(55);
        state.last_message_at = 99;
    });
    let mut record = f.session();
    let mut state: SessionState = serde_json::from_value(record.payload.clone()).unwrap();
    f.worker
        .review(&mut record, &mut state, "identity conflict", 100)
        .await
        .unwrap();
    assert_eq!(discord.sent.lock().unwrap().len(), 1);
    assert_eq!(record.last_error.as_deref(), Some("identity conflict"));
    assert_eq!(
        state.last_message,
        format!(
            "Bot hosting is paused for match #{}. An admin can check `/admin dota status pending_match:{}` for details before resuming bot hosting.",
            f.pending, f.pending
        )
    );
    discord.failures.store(1, Ordering::SeqCst);
    record.phase = Phase::Cancelled;
    state.pending_status = Some("Terminal resolution complete".into());
    f.worker.save(&mut record, &state, 101).await.unwrap();
    f.worker
        .announce(&mut record, &mut state, "Terminal resolution complete", 101)
        .await
        .unwrap();
    assert!(state.pending_status.is_some());
    f.worker.tick(&f.port, 110).await.unwrap();
    assert!(f.state().pending_status.is_some());
    assert_eq!(discord.sent.lock().unwrap().len(), 1);
    f.worker.tick(&f.port, 131).await.unwrap();
    let state: SessionState = serde_json::from_value(f.session().payload).unwrap();
    assert!(state.pending_status.is_none());
    assert_eq!(state.status_failures, 0);
    assert_eq!(state.status_retry_at, 0);
    assert_eq!(state.last_message, "Terminal resolution complete");
    assert_eq!(discord.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn failed_status_delivery_backs_off_across_reload_and_keeps_latest_content() {
    for phase in [Phase::NeedsReview, Phase::Recorded] {
        let mut f = Fixture::new(false);
        let discord = Arc::new(TestDiscord::default());
        discord.failures.store(100, Ordering::SeqCst);
        f.worker.discord = discord.clone();
        f.update_state(|record, state| {
            record.phase = phase;
            state.channel_id = Some(55);
        });
        let mut now = 100;
        for (index, delay) in [30, 60, 120, 240, 300, 300].into_iter().enumerate() {
            let mut record = f.session();
            let mut state = f.state();
            f.worker
                .announce(&mut record, &mut state, "Earlier status", now)
                .await
                .unwrap();
            assert_eq!(state.status_retry_at, now + delay);
            assert_eq!(discord.failures.load(Ordering::SeqCst), 99 - index);
            // Reload the durable outbox as a restarted worker would. A new
            // status must not bypass the failed destination's retry deadline.
            let mut record = f.session();
            let mut state = f.state();
            f.worker
                .announce(&mut record, &mut state, "Latest status", now + delay - 1)
                .await
                .unwrap();
            assert_eq!(discord.failures.load(Ordering::SeqCst), 99 - index);
            assert_eq!(f.state().pending_status.as_deref(), Some("Latest status"));
            now += delay;
        }
        discord.failures.store(0, Ordering::SeqCst);
        let mut record = f.session();
        let mut state = f.state();
        let content = state.pending_status.clone().unwrap();
        f.worker
            .announce(&mut record, &mut state, &content, now)
            .await
            .unwrap();
        assert_eq!(state.last_message, "Latest status");
        assert!(state.pending_status.is_none());
        assert_eq!(state.status_retry_at, 0);
        assert_eq!(state.status_failures, 0);
        assert_eq!(discord.sent.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn recorded_resolution_requires_completed_settlement_then_releases_account() {
    let f = Fixture::new(false);
    f.launch().await;
    f.running(Some(5));
    f.worker.tick(&f.port, 150).await.unwrap();
    guild_resolution_command(
        f.worker.path.clone(),
        1,
        f.pending,
        42,
        "recorded".into(),
        888,
        "Verified and manually recorded".into(),
    )
    .await
    .unwrap();
    f.complete(Some("radiant"));
    let connection = rusqlite::Connection::open(&f.worker.path).unwrap();
    connection.execute("INSERT INTO matches(match_id,team1_players,team2_players,winning_team,guild_id,pending_match_id) VALUES(321,'[1,2,3,4,5]','[6,7,8,9,10]',1,1,?1)", [f.pending]).unwrap();
    f.worker.tick(&f.port, 160).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert!(
        !f.port
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "destroy")
    );
    PendingMatchRepository::new(&f.worker.path)
        .delete_pending_match(1, f.pending)
        .unwrap();
    f.worker.tick(&f.port, 165).await.unwrap();
    f.worker.tick(&f.port, 170).await.unwrap();
    assert_eq!(f.session().phase, Phase::Recorded);
    assert!(
        DotaSessionRepository::new(&f.worker.path)
            .active_sessions()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        serde_json::from_value::<SessionState>(f.session().payload)
            .unwrap()
            .recorded_match_id,
        Some(321)
    );
}

#[tokio::test]
async fn stale_gc_cache_does_not_pause_betting() {
    let f = Fixture::new(false);
    f.launch().await;
    assert!(f.betting_open(115));
    f.port.observation_stale.store(true, Ordering::SeqCst);
    f.worker.tick(&f.port, 120).await.unwrap();
    assert!(f.betting_open(120));
    f.worker.tick(&f.port, 125).await.unwrap();
    assert!(f.betting_open(125));
    assert!(!f.betting_open(1000));
}

#[tokio::test]
async fn incomplete_shuffle_setup_cannot_claim_or_create_a_dota_lobby() {
    let f = Fixture::preview(DotaHostTestMode::RealLobby, true);
    let repo = PendingMatchRepository::new(&f.worker.path);
    let mut pending = repo.pending_match(1, f.pending).unwrap().unwrap();
    pending
        .state
        .extra
        .insert("shuffle_setup_complete".into(), false.into());
    repo.replace_pending_match_for_tests(1, f.pending, &pending.state)
        .unwrap();
    f.worker.tick(&f.port, 100).await.unwrap();
    assert!(
        DotaSessionRepository::new(&f.worker.path)
            .active_sessions()
            .unwrap()
            .is_empty()
    );
    assert!(f.port.calls.lock().unwrap().is_empty());
    pending
        .state
        .extra
        .insert("shuffle_setup_complete".into(), true.into());
    repo.replace_pending_match_for_tests(1, f.pending, &pending.state)
        .unwrap();
    f.worker.tick(&f.port, 105).await.unwrap();
    assert_eq!(
        DotaSessionRepository::new(&f.worker.path)
            .active_sessions()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(*f.port.calls.lock().unwrap(), vec!["create".to_owned()]);
}

#[tokio::test]
async fn allocation_watchdog_preserves_launched_identity_and_does_not_relaunch() {
    let f = Fixture::new(false);
    f.launch().await;
    f.port.lobby.lock().unwrap().as_mut().unwrap().match_id = Some(888);
    f.port.calls.lock().unwrap().clear();
    let started = f.state().launch_requested_at.unwrap();
    f.worker.tick(&f.port, started + 299).await.unwrap();
    assert_eq!(f.session().phase, Phase::Launching);
    f.worker.tick(&f.port, started + 300).await.unwrap();
    let session = f.session();
    assert_eq!(session.phase, Phase::NeedsReview);
    assert!(session.last_error.unwrap().contains("five minutes"));
    assert_eq!(session.valve_match_id.as_deref(), Some("888"));
    let pending = PendingMatchRepository::new(&f.worker.path)
        .pending_match(1, f.pending)
        .unwrap()
        .unwrap();
    assert!(
        pending.state.betting_open(started + 300),
        "operator review must not pause the timed betting window"
    );
    assert!(f.port.calls.lock().unwrap().is_empty());
    assert_eq!(f.recorder.count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn allocation_watchdog_recovers_missing_launch_timestamp_without_resetting_clock() {
    let f = Fixture::new(false);
    f.launch().await;
    f.update_state(|_, state| {
        state.launch_requested_at = None;
        state.allocation_observed_at = None;
        state.last_allocation_log_at = None;
    });
    f.port.calls.lock().unwrap().clear();
    f.worker.tick(&f.port, 200).await.unwrap();
    assert_eq!(f.state().allocation_observed_at, Some(200));
    assert_eq!(f.state().last_allocation_log_at, Some(200));
    f.worker.tick(&f.port, 205).await.unwrap();
    assert_eq!(f.state().last_allocation_log_at, Some(200));
    // A new worker must use the durable first observation, not a fresh timer.
    let worker = DotaHostWorker::new(
        &f.worker.path,
        f.worker.config.clone(),
        f.worker.recorder.clone(),
        f.worker.discord.clone(),
        f.worker.live.clone(),
    );
    worker.tick(&f.port, 499).await.unwrap();
    assert_eq!(f.session().phase, Phase::Launching);
    worker.tick(&f.port, 500).await.unwrap();
    assert_eq!(f.session().phase, Phase::NeedsReview);
    assert_eq!(f.state().allocation_observed_at, Some(200));
    assert!(f.port.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn allocation_watchdog_does_not_timeout_a_running_game() {
    let f = Fixture::new(false);
    f.launch().await;
    f.worker.tick(&f.port, 150).await.unwrap();
    f.running(None);
    f.worker.tick(&f.port, 1000).await.unwrap();
    assert_eq!(f.session().phase, Phase::Running);
    assert!(f.session().last_error.is_none());
}

#[tokio::test]
async fn archived_terminal_status_is_retired_durably_but_review_still_retries() {
    for phase in [
        Phase::Recorded,
        Phase::Cancelled,
        Phase::Failed,
        Phase::NeedsReview,
    ] {
        let mut f = Fixture::new(false);
        let discord = Arc::new(TestDiscord::default());
        discord.archived.store(true, Ordering::SeqCst);
        f.worker.discord = discord.clone();
        f.update_state(|record, state| {
            record.phase = phase;
            state.channel_id = Some(55);
            state.message_id = Some(66);
        });
        let mut record = f.session();
        let mut state = f.state();
        f.worker
            .announce(&mut record, &mut state, "Final status", 100)
            .await
            .unwrap();
        assert_eq!(f.state().pending_status.is_some(), phase.is_active());
        assert_eq!(f.session().phase, phase);
        assert_ne!(
            f.state().last_message,
            "Final status",
            "failed edit is not a receipt"
        );
        assert_eq!(
            f.state().message_id,
            if phase.is_active() { None } else { Some(66) }
        );
        let restarted = DotaHostWorker::new(
            f.worker.path.clone(),
            f.worker.config.clone(),
            f.worker.recorder.clone(),
            f.worker.discord.clone(),
            f.worker.live.clone(),
        );
        restarted.retry_terminal_status(1000).await.unwrap();
        assert_eq!(discord.archived_attempts.load(Ordering::SeqCst), 1);
        if phase.is_active() {
            let mut record = f.session();
            let mut state = f.state();
            restarted
                .announce(&mut record, &mut state, "Final status", 1000)
                .await
                .unwrap();
            assert_eq!(discord.archived_attempts.load(Ordering::SeqCst), 2);
        }
    }
}
