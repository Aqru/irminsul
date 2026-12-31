use std::collections::HashMap;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anime_game_data::AnimeGameData;
use anyhow::{Context, Result, anyhow};
use auto_artifactarium::{
    ConnectionPacket, GameCommand, GamePacket, GameSniffer, matches_achievement_packet,
    matches_avatar_packet, matches_item_packet,
};
use base64::prelude::*;
use chrono::prelude::*;
use flate2::read::GzDecoder;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::app::SavedAppState;
use crate::capture::{BackendType, CaptureError, create_capture};
use crate::decoder::Decoder;
use crate::fight::journal::Journal;
use crate::follow::Follow;
use crate::live::{Live, Outcome};
use crate::parts::Parts;
use crate::player_data::PlayerData;
use crate::tally::Tally;
use crate::theater::Theater;
use crate::today::Today;
use crate::turn::{self, Mark};
use crate::{APP_ID, AppState, DataUpdated, Fights, Message, State, game, quiet};

struct AppStateManager {
    app_state: AppState,
    state_tx: watch::Sender<AppState>,
}

impl AppStateManager {
    fn new(app_state: AppState, state_tx: watch::Sender<AppState>) -> Self {
        Self {
            app_state,
            state_tx,
        }
    }

    pub fn update_app_state(&mut self, state: State) {
        self.app_state.state = state;
        let _ = self.state_tx.send(self.app_state.clone());
    }

    pub fn update_capturing_state(&mut self, capturing: bool) {
        self.app_state.capturing = capturing;
        let _ = self.state_tx.send(self.app_state.clone());
    }

    pub fn update_taken(&mut self, taken: bool) {
        if self.app_state.taken != taken {
            self.app_state.taken = taken;
            let _ = self.state_tx.send(self.app_state.clone());
        }
    }

    pub fn update_fights(&mut self, fights: Fights, saved: usize) {
        if (self.app_state.fights, self.app_state.fights_saved) != (fights, saved) {
            self.app_state.fights = fights;
            self.app_state.fights_saved = saved;
            let _ = self.state_tx.send(self.app_state.clone());
        }
    }

    pub fn update_timestamps(&mut self, updated: DataUpdated) {
        self.app_state.updated = updated;
        let _ = self.state_tx.send(self.app_state.clone());
    }
}

pub struct Monitor {
    app_state: AppStateManager,
    ui_message_rx: mpsc::UnboundedReceiver<Message>,
    log_packet_rx: watch::Receiver<bool>,
    player_data: PlayerData,
    decoder: Decoder,
    capture_cancel_token: Option<CancellationToken>,
    packet_tx: mpsc::UnboundedSender<Vec<u8>>,
    packet_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    capture_backend: BackendType,
    capture_failed_tx: mpsc::UnboundedSender<String>,
    capture_failed_rx: mpsc::UnboundedReceiver<String>,
    follow: Option<Follow>,
    live: Live,
    tally: Tally,
    /// None: the player has not asked for the fights.
    journal: Option<Journal>,
    /// Where a window writes the fights. Without one they go next to the stash.
    window_fights: Option<PathBuf>,
    /// Written by the journals that are closed.
    fights_saved: usize,
    /// While we listen.
    mark: Option<Mark>,
    /// While we listen with a window and record the fights.
    records: Option<Mark>,
    pub(crate) listens_name: String,
    pub(crate) records_name: String,
    /// None: the player has not asked for the Theater.
    theater: Option<Theater>,
    /// None: the player has not asked for it.
    today: Option<Today>,
    /// What the player lets us read, null with a window.
    parts_rx: Option<watch::Receiver<Parts>>,
    pub(crate) is_game_open: fn() -> Option<bool>,
}

impl Monitor {
    pub async fn new(
        state_tx: watch::Sender<AppState>,
        mut ui_message_rx: mpsc::UnboundedReceiver<Message>,
        log_packet_rx: watch::Receiver<bool>,
        capture_backend: BackendType,
        export_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let mut app_state = AppStateManager::new(state_tx.borrow().clone(), state_tx.clone());
        let game_data = get_database(&mut app_state, &mut ui_message_rx).await?;
        let player_data = PlayerData::new(game_data);
        let keys = load_keys()?;
        let decoder = Decoder::new(GameSniffer::new().set_initial_keys(keys));
        let (packet_tx, packet_rx) = mpsc::unbounded_channel();
        let (capture_failed_tx, capture_failed_rx) = mpsc::unbounded_channel();
        let follow = export_dir
            .map(Follow::new)
            .transpose()
            .context("can't use the export folder")?;

        Ok(Self {
            app_state,
            player_data,
            ui_message_rx,
            log_packet_rx,
            decoder,
            capture_cancel_token: None,
            packet_tx,
            packet_rx,
            capture_backend,
            capture_failed_tx,
            capture_failed_rx,
            follow,
            live: Live::default(),
            tally: Tally::default(),
            journal: None,
            window_fights: None,
            fights_saved: 0,
            mark: None,
            records: None,
            #[cfg(not(test))]
            listens_name: turn::LISTENS.into(),
            #[cfg(not(test))]
            records_name: turn::RECORDS.into(),
            #[cfg(test)]
            listens_name: turn::test_name(turn::LISTENS),
            #[cfg(test)]
            records_name: turn::test_name(turn::RECORDS),
            theater: None,
            today: None,
            parts_rx: None,
            is_game_open: game::is_open,
        })
    }

    /// With a window: the player ticks the fights there.
    pub fn fights_to(mut self, dir: PathBuf) -> Self {
        self.window_fights = Some(dir);
        self
    }

    /// Without a window: the parts come from the control file.
    pub fn obey(mut self, parts: watch::Receiver<Parts>) -> Self {
        self.take_parts(parts.borrow().clone());
        self.parts_rx = Some(parts);
        self
    }

    pub(crate) fn take_parts(&mut self, parts: Parts) {
        let Some(follow) = &mut self.follow else {
            return;
        };
        if follow.parts().stash && !parts.stash {
            self.player_data.forget();
            self.live = Live::default();
        }
        let fights = parts.fights;
        match (parts.theater, &self.theater) {
            (true, None) => self.theater = Some(Theater::new(follow.dir())),
            (false, Some(_)) => {
                self.theater = None;
                follow.on_theater(false);
            }
            _ => (),
        }
        if parts.today != self.today.is_some() {
            self.today = parts.today.then(|| Today::new(follow.dir()));
            if let Some(today) = &mut self.today {
                today.on_account(follow.account());
            }
            follow.on_today(false);
        }
        follow.on_parts(parts);
        self.record_fights(fights);
    }

    /// The network is open only together with the game: the capture starts long before its login.
    pub(crate) fn watch_game(&mut self) {
        let Some(follow) = &self.follow else {
            return;
        };
        let open = (self.is_game_open)().or(follow.game());
        let listening = self.capture_cancel_token.is_some();
        if open == Some(false) && listening {
            tracing::info!("the game is closed");
            self.handle_ui_msg(Message::StopCapture);
            // Nobody is on the scene any more. The next tick writes the fight that was going on.
            if let Some(journal) = &mut self.journal {
                journal.on_game_closed();
            }
            if let Some(theater) = &mut self.theater {
                theater.on_game_closed();
            }
            if let Some(today) = &mut self.today {
                today.on_game_closed();
            }
        }
        let Some(follow) = &mut self.follow else {
            return;
        };
        if open == Some(false) {
            follow.on_game_closed();
            follow.on_taken(None);
        } else if !listening && !follow.waits_for_retry() {
            self.handle_ui_msg(Message::StartCapture);
        }
        let listening = self.capture_cancel_token.is_some();
        if let Some(follow) = &mut self.follow {
            follow.on_game(open, listening);
        }
    }

    pub async fn run(mut self) {
        self.app_state.update_app_state(State::Main);
        let mut tick = tokio::time::interval(Duration::from_secs(1));

        loop {
            #[rustfmt::skip]
                tokio::select! {
                    Some(packet) = self.packet_rx.recv() => self.handle_packet(packet, Instant::now()),
                    Some(msg) = self.ui_message_rx.recv() => self.handle_ui_msg(msg),
                    Some(error) = self.capture_failed_rx.recv() => self.handle_capture_failed(error),
                    _ = tick.tick() => if self.follow.is_some() {
                        self.watch_game();
                        self.follow_tick(Instant::now());
                    } else {
                        self.window_tick(Utc::now().timestamp_millis());
                    }
                }
        }
    }

    /// Off until the player asks for it. Turned off in the middle of a fight, it keeps what there is.
    fn record_fights(&mut self, on: bool) {
        let dir = match &self.follow {
            Some(follow) => Some(follow.dir().join("fights")),
            None => self.window_fights.clone(),
        };
        match (dir, on) {
            (Some(dir), true) if self.journal.is_none() => {
                self.journal = Some(Journal::new(dir));
            }
            (_, false) => {
                if let Some(journal) = self.journal.take() {
                    self.fights_saved += journal.close(|guid| self.player_data.artifact(guid));
                }
                if let Some(follow) = &mut self.follow {
                    follow.on_fights(false);
                }
            }
            _ => (),
        }
    }

    /// Once a second, and only with a window.
    pub(crate) fn window_tick(&mut self, at: i64) {
        if self.app_state.app_state.taken && !turn::is_taken(&self.listens_name) {
            self.app_state.update_taken(false);
        }
        let mut fights = Fights::Off;
        let mut saved = self.fights_saved;
        if let Some(journal) = &mut self.journal {
            journal.tick(at, |guid| self.player_data.artifact(guid));
            saved += journal.saved();
            fights = match () {
                () if journal.is_lost(at) => Fights::Lost,
                () if journal.knows_team() => Fights::Records,
                () => Fights::Waits,
            };
        }
        self.app_state.update_fights(fights, saved);
        let records = self.mark.is_some() && matches!(fights, Fights::Waits | Fights::Records);
        match (records, &self.records) {
            (true, None) => self.records = turn::take(&self.records_name),
            (false, Some(_)) => self.records = None,
            _ => (),
        }
    }

    /// Our turn to listen. False: another program does, and it is told to the player.
    fn take_turn(&mut self) -> bool {
        if self.mark.is_none() {
            self.mark = turn::take(&self.listens_name);
        }
        let taken = self.mark.is_none();
        self.app_state.update_taken(taken);
        if let Some(follow) = &mut self.follow {
            follow.on_taken(taken.then(|| turn::is_taken(&self.records_name)));
        }
        !taken
    }

    fn handle_capture_failed(&mut self, error: String) {
        self.capture_cancel_token = None;
        self.mark = None;
        self.app_state.update_capturing_state(false);
        if let Some(follow) = &mut self.follow {
            follow.on_capture_failed(error, Instant::now());
        } else {
            tracing::error!("Capture ended: {error}");
        }
    }

    pub(crate) fn follow_tick(&mut self, now: Instant) {
        if let Some(parts) = &mut self.parts_rx
            && parts.has_changed().unwrap_or(false)
        {
            let parts = parts.borrow_and_update().clone();
            self.take_parts(parts);
        }
        let Some(follow) = &mut self.follow else {
            return;
        };
        if follow.has_snapshot() && self.live.tick(&mut self.player_data, now) == Outcome::Changed {
            follow.on_change(now);
        }
        if follow.export_due(now) && self.live.settled() {
            // Always the full stash, whatever is chosen in the window for manual exports.
            let settings = SavedAppState::default().export_settings;
            match self.player_data.export_genshin_optimizer(&settings) {
                Ok(good) => follow.export(good),
                Err(e) => follow.on_export_failed(&e.to_string()),
            }
        }
        if let Some(journal) = &mut self.journal {
            let at = Utc::now().timestamp_millis();
            journal.tick(at, |guid| self.player_data.artifact(guid));
            follow.on_fights(journal.is_lost(at));
        }
        if let Some(theater) = &self.theater {
            follow.on_theater(theater.is_lost(Utc::now().timestamp_millis()));
        }
        if let Some(today) = &self.today {
            follow.on_today(today.is_lost(Utc::now().timestamp_millis()));
        }
        let retry = follow.take_capture_retry(now);
        follow.tick(now);
        if retry && self.capture_cancel_token.is_none() {
            self.handle_ui_msg(Message::StartCapture);
        }
    }

    pub(crate) fn handle_ui_msg(&mut self, msg: Message) {
        match msg {
            Message::StartCapture => {
                if self.capture_cancel_token.is_some() {
                    tracing::warn!("Capture start request with an existing cancel token");
                }

                if !self.take_turn() {
                    return;
                }

                // Spawn capture task.
                let cancel_token = CancellationToken::new();
                let capture = capture_task(
                    cancel_token.clone(),
                    self.packet_tx.clone(),
                    self.capture_backend,
                    self.follow.as_ref().is_some_and(Follow::is_retrying),
                );
                let failed_tx = self.capture_failed_tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = capture.await {
                        let _ = failed_tx.send(e.to_string());
                    }
                });
                self.capture_cancel_token = Some(cancel_token);
                self.app_state.update_capturing_state(true);
            }
            Message::StopCapture => {
                let Some(cancel_token) = self.capture_cancel_token.take() else {
                    tracing::warn!("Capture stop request with no current cancel token");
                    return;
                };
                cancel_token.cancel();
                self.mark = None;
                // The fight that was going on is written by the next tick.
                if self.follow.is_none()
                    && let Some(journal) = &mut self.journal
                {
                    journal.on_game_closed();
                }
                self.app_state.update_capturing_state(false);
            }
            Message::RecordFights(on) => self.record_fights(on),
            Message::ExportGenshinOptimizer(settings, reply_tx) => {
                let _ = reply_tx.send(self.player_data.export_genshin_optimizer(&settings));
            }
            _ => (),
        }
    }

    pub(crate) fn handle_packet(&mut self, packet: Vec<u8>, now: Instant) {
        if let Some(follow) = &mut self.follow {
            follow.on_traffic(now);
        }
        let packets = self.decoder.receive(packet);
        if let Some(follow) = &mut self.follow {
            follow.on_missed(self.decoder.missed());
        }
        if let Some(journal) = &mut self.journal {
            journal.on_missed(self.decoder.missed());
        }
        for (from_server, packet) in packets {
            self.handle_game_packet(from_server, packet, now);
        }
    }

    fn handle_game_packet(&mut self, from_server: bool, packet: GamePacket, now: Instant) {
        let login = matches!(
            packet,
            GamePacket::Connection(ConnectionPacket::HandshakeRequested)
        );
        if login && let Some(journal) = &mut self.journal {
            journal.on_login(Utc::now().timestamp_millis());
        }
        if let Some(follow) = &mut self.follow {
            follow.on_packet(&packet, now);
            if login {
                self.live.on_login(&self.player_data);
                self.tally.on_login(now);
                if let Some(theater) = &mut self.theater {
                    theater.on_login(Utc::now().timestamp_millis());
                }
                if let Some(today) = &mut self.today {
                    today.on_login(Utc::now().timestamp_millis());
                }
            }
        }
        let GamePacket::Commands(commands) = packet else {
            return;
        };

        let log_packets = *self.log_packet_rx.borrow_and_update();

        let mut updated = self.app_state.app_state.updated.clone();
        let mut has_new_data = false;

        for command in commands {
            let _span = tracing::info_span!("packet id {}", command.command_id);
            if log_packets {
                if let Err(e) = log_command(&command) {
                    tracing::info!("error logging command {e}");
                }
            }

            if let Some(journal) = &mut self.journal
                && let Some(body) = command.proto_data.get(usize::from(command.header_len)..)
            {
                journal.on_command(Utc::now().timestamp_millis(), command.command_id, body);
            }

            if from_server
                && let Some(theater) = &mut self.theater
                && let Some(body) = command.proto_data.get(usize::from(command.header_len)..)
            {
                let at = Utc::now().timestamp_millis();
                let who = |guid| self.player_data.character(guid);
                theater.on_command(at, command.command_id, body, who);
            }

            if from_server
                && let Some(today) = &mut self.today
                && let Some(body) = command.proto_data.get(usize::from(command.header_len)..)
            {
                today.on_command(Utc::now().timestamp_millis(), command.command_id, body);
            }

            if from_server && let Some(follow) = &self.follow {
                let ours = |message: &[u8]| self.live.is_ours(&self.player_data, message);
                self.tally
                    .on_command(&command, follow.has_snapshot(), ours, now);
            }

            if self.follow.as_ref().is_some_and(|f| !f.parts().stash) {
                continue;
            }

            if let Some(items) = matches_item_packet(&command) {
                tracing::info!("Found item packet with {} items", items.len());
                self.player_data.process_items(&items);
                updated.items_updated = Some(Instant::now());
                if let Some(follow) = &mut self.follow {
                    follow.on_items(now);
                    if follow.has_snapshot() {
                        let uid = self.live.on_snapshot(&self.player_data);
                        follow.on_account(uid);
                        if let Some(today) = &mut self.today {
                            today.on_account(uid);
                        }
                    }
                }
                has_new_data = true;
            } else if let Some(avatars) = matches_avatar_packet(&command) {
                tracing::info!("Found avatar packet with {} avatars", avatars.len());
                self.player_data.process_characters(&avatars);
                updated.characters_updated = Some(Instant::now());
                if let Some(follow) = &mut self.follow {
                    follow.on_characters(now);
                    if follow.has_snapshot() {
                        let uid = self.live.on_snapshot(&self.player_data);
                        follow.on_account(uid);
                        if let Some(today) = &mut self.today {
                            today.on_account(uid);
                        }
                    }
                }
                has_new_data = true;
            } else if let Some(achievements) = matches_achievement_packet(&command) {
                tracing::info!(
                    "Found achievement packet with {} achievements",
                    achievements.len()
                );
                self.player_data.process_achievements(&achievements);
                updated.achievements_updated = Some(Instant::now());
                has_new_data = true;
            } else if from_server
                && let Some(follow) = &mut self.follow
                && follow.has_snapshot()
                && self.live.on_command(&mut self.player_data, &command, now) == Outcome::Changed
            {
                follow.on_change(now);
            }
        }

        if has_new_data {
            self.app_state.update_timestamps(updated);
        }
    }
}

async fn get_database(
    app_state: &mut AppStateManager,
    _ui_message_rx: &mut mpsc::UnboundedReceiver<Message>,
) -> Result<AnimeGameData> {
    app_state.update_app_state(State::CheckingForData);

    static DATABASE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_data.gz"));
    let reader = GzDecoder::new(DATABASE);
    let db = anime_game_data::AnimeGameData::new_from_reader(reader)?;

    Ok(db)
}

async fn capture_task(
    cancel_token: CancellationToken,
    packet_tx: mpsc::UnboundedSender<Vec<u8>>,
    backend: BackendType,
    is_retry: bool,
) -> Result<()> {
    let mut capture = create_capture(backend)
        .map_err(|e| anyhow!("Error creating packet capture using {:?}: {e}", backend))?;
    if !is_retry {
        tracing::info!("starting capture");
    }
    let mut failing = false;
    loop {
        let packet = tokio::select!(
            packet = capture.next_packet() => packet,
            _ = cancel_token.cancelled() => break,
        );
        let packet = match packet {
            Ok(packet) => {
                if std::mem::take(&mut failing) {
                    quiet::capture().over("packet");
                }
                packet
            }
            // Every device is gone (sleep, network change): asking again would spin forever.
            Err(e @ (CaptureError::CaptureClosed | CaptureError::ChannelClosed)) => {
                return Err(anyhow!("{e}"));
            }
            Err(e) => {
                failing = true;
                let news = quiet::capture().news("packet", &e.to_string());
                if let Some(silent) = news {
                    tracing::error!("Error receiving packet: {e}{}", quiet::before(silent));
                }
                continue;
            }
        };

        if let Err(e) = packet_tx.send(packet) {
            tracing::error!("Error sending captured packet to monitor: {e}");
        }
    }
    tracing::info!("ending capture");
    Ok(())
}

fn log_command(command: &GameCommand) -> Result<()> {
    let mut packet_log_path = eframe::storage_dir(APP_ID).context("Storage dir not found")?;
    packet_log_path.push("packet_log");
    fs::create_dir_all(&packet_log_path)?;

    let now = Local::now();
    packet_log_path.push(format!(
        "{}-{}.bin",
        now.format("%Y-%m-%d_%H-%M-%S%.f"),
        command.command_id
    ));

    let file = fs::File::create(&packet_log_path)
        .with_context(|| format!("can't create file {packet_log_path:?}"))?;
    let mut writer = BufWriter::new(file);
    writer.write_all(&command.proto_data)?;

    Ok(())
}

pub(crate) fn load_keys() -> Result<HashMap<u16, Vec<u8>>> {
    let keys: HashMap<u16, String> = serde_json::from_slice(include_bytes!("../keys/gi.json"))?;

    keys.iter()
        .map(|(key, value)| -> Result<_, _> { Ok((*key, BASE64_STANDARD.decode(value)?)) })
        .collect::<Result<HashMap<_, _>>>()
}
