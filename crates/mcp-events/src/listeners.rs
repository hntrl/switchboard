//! Attaches MCP servers, and runs a listener for each event type they were attached for.

use std::collections::HashMap;
use std::sync::{Arc, Once};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Url;
use reqwest::redirect::Policy;
use serde::Deserialize;
use serde_json::Value;
use switchboard_dialect::ast::{Name, Secret, Statement};
use switchboard_dialect::catalog::{McpServer, Offer};
use switchboard_dialect::types::{Const, Type};
use switchboard_dialect::{Diagnostic, SqlState};
use switchboard_store::{
    Arrival, Batch, Error, Failure, Listener, Offers, Outage, Outcome, Skipped, Status, Store,
    replace_text,
};
use tokio::sync::{Mutex, watch};
use tokio::task::{AbortHandle, JoinSet};

use crate::client::{
    Client, Descriptor, Fault, Messages, Occurrence, Position, Subscription, answer,
};
use crate::rpc;
use crate::schema;
use crate::webhook::Receiver;

/// The shortest wait between polls, whatever the server asks for.
const POLL_FLOOR: Duration = Duration::from_secs(1);
/// The longest wait before trying a server again.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// How long a stream has to confirm its subscription.
const CONFIRM: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct Config {
    /// The `https` URL where MCP servers can reach this service, to receive webhooks.
    pub public_url: Option<String>,
    /// How often to read the event types of a server with AUTO REFRESH, besides when the
    /// server says they changed.
    pub refresh_every: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            public_url: None,
            refresh_every: Duration::from_secs(600),
        }
    }
}

pub struct Listeners {
    pub(crate) store: Arc<Store>,
    http: reqwest::Client,
    pub(crate) receiver: Receiver,
    refresh_every: Duration,
    /// Wakes [`Self::run`] when a server is attached, altered or detached.
    changed: watch::Sender<()>,
    /// Whether the log takes what these report.
    outage: Mutex<Outage>,
}

/// What [`Listeners::run`] keeps running.
enum Task {
    Listen(Listener),
    Refresh(Arc<McpServer>),
}

/// Why a listener isn't listening.
pub(crate) enum Trouble {
    /// It may pass.
    Retry(Diagnostic),
    /// It won't, until someone changes something.
    Stop(Diagnostic),
    /// The listener was replaced or detached.
    Unwanted,
}

type Listening<T = ()> = Result<T, Trouble>;

impl From<Fault> for Trouble {
    fn from(fault: Fault) -> Self {
        let lasting = match &fault {
            Fault::Refused(error) => refusal_lasts(error),
            Fault::Failed(..) => false,
        };
        if lasting {
            Self::Stop(fault.diagnostic())
        } else {
            Self::Retry(fault.diagnostic())
        }
    }
}

impl From<Error> for Trouble {
    fn from(error: Error) -> Self {
        Self::Retry(diagnostic(&error))
    }
}

fn diagnostic(error: &Error) -> Diagnostic {
    Diagnostic::new(error.to_string(), None).code(error.code())
}

/// Whether asking again would get the same refusal. A changed schema is worth another try,
/// because listing the server's events again picks it up.
fn refusal_lasts(error: &rpc::Error) -> bool {
    match error.code {
        rpc::NOT_FOUND | rpc::FORBIDDEN | rpc::INVALID_PARAMS | rpc::METHOD_NOT_FOUND => true,
        rpc::UNSUPPORTED => error.data["reason"] != "schema_changed",
        _ => false,
    }
}

impl Listeners {
    pub fn new(store: Arc<Store>, config: Config) -> Self {
        static TLS: Once = Once::new();
        TLS.call_once(|| {
            #[expect(
                deprecated,
                reason = "aws-lc-rs has post-quantum keys, and needs cmake"
            )]
            let ring = rustls::crypto::ring::default_provider();
            // It fails only if the process already chose one, which is as good.
            let _ = ring.install_default();
        });
        let http = reqwest::Client::builder()
            // A redirect could take the token to another server.
            .redirect(Policy::none())
            .build()
            .expect("the TLS provider is installed");
        Self {
            store,
            http,
            receiver: Receiver::new(config.public_url),
            refresh_every: config.refresh_every,
            changed: watch::Sender::new(()),
            outage: Mutex::new(Outage::new("mcp_servers")),
        }
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// Runs `statements` as `caller`, all of them or none. The MCP servers that an ATTACH or a
    /// REFRESH names are asked what they offer first, so that nothing waits for them.
    pub async fn run_call(
        &self,
        caller: &str,
        statements: &[Statement],
    ) -> Result<Vec<Outcome>, Failure> {
        let mut offers = Offers::new();
        for (n, statement) in statements.iter().enumerate() {
            let (Statement::AttachMcpServer { server, .. }
            | Statement::RefreshMcpServer { server }) = statement
            else {
                continue;
            };
            let is_same = |earlier| mcp_server(earlier).is_some_and(|name| name == server);
            let offered = if statements[..n].iter().any(is_same) {
                let problem = format!("an earlier statement in this call changes `{server}`");
                Err(Error::Rejected(
                    Diagnostic::new(problem, server.at)
                        .hint("send this one by itself, in the next call"),
                ))
            } else {
                self.offers(statement, server).await
            };
            offers.insert(
                n,
                offered.map_err(|error| Failure::at(statements, n, error))?,
            );
        }
        let outcomes = self.store.run(caller, statements, &offers).await?;
        if statements.iter().any(|one| mcp_server(one).is_some()) {
            self.changed.send_replace(());
        }
        Ok(outcomes)
    }

    /// What the server `name` of `statement`, an ATTACH or a REFRESH, offers.
    async fn offers(&self, statement: &Statement, name: &Name) -> Result<Vec<Offer>, Error> {
        let server = self.store.catalog().await?.attaching(statement)?;
        let refused = |problem: String| Error::Rejected(Diagnostic::new(problem, name.at));
        check_url(&server.url).map_err(refused)?;
        let token = match statement {
            Statement::AttachMcpServer { token, .. } => token.clone(),
            _ => self.store.token(&server).await?,
        };
        let offered = self.client(&server, token.clone()).list().await;
        let offered = offered.map_err(|fault| {
            let problem = fault.to_string();
            refused(match token {
                // The server could have quoted it.
                Some(token) => token.hide_in(&problem),
                None => problem,
            })
        })?;
        Ok(offered.into_iter().map(offer).collect())
    }

    /// Runs the listeners of every attached server, and refreshes the ones that ask for it. It
    /// never returns. Dropping it stops
    /// them; each resumes from its cursor the next time.
    pub async fn run(self: Arc<Self>) {
        let mut changed = self.changed.subscribe();
        let mut tasks = JoinSet::new();
        let mut running: HashMap<(String, i64), AbortHandle> = HashMap::new();
        loop {
            changed.borrow_and_update();
            let listeners = self.store.listeners().await;
            self.note(&listeners).await;
            match listeners {
                Ok(listeners) => {
                    let mut wanted = HashMap::new();
                    for listener in listeners {
                        let server = &listener.server;
                        if server.auto_refresh {
                            // No event has a server's name, which has no dot in it.
                            let key = (server.name.clone(), listener.since);
                            wanted.insert(key, Task::Refresh(server.clone()));
                        }
                        let key = (listener.event(), listener.since);
                        wanted.insert(key, Task::Listen(listener));
                    }
                    running.retain(|key, task| {
                        let keep = wanted.contains_key(key);
                        if !keep {
                            task.abort();
                        }
                        keep
                    });
                    for (key, task) in wanted {
                        running.entry(key).or_insert_with(|| match task {
                            Task::Listen(listener) => tasks.spawn(self.clone().listen(listener)),
                            Task::Refresh(server) => tasks.spawn(self.clone().keep_fresh(server)),
                        });
                    }
                    while tasks.try_join_next().is_some() {}
                    // `self` holds the sender, so this can't fail.
                    let _ = changed.changed().await;
                }
                Err(_) => tokio::time::sleep(POLL_FLOOR).await,
            }
        }
    }

    fn client(&self, server: &McpServer, token: Option<Secret>) -> Client {
        Client::new(self.http.clone(), server.url.clone(), token)
    }

    /// Reads the event types of `server` again when it says that they changed, and every so
    /// often in case it doesn't.
    async fn keep_fresh(self: Arc<Self>, server: Arc<McpServer>) {
        loop {
            // Opened first, so that no change falls in between.
            let changes = match self.store.token(&server).await {
                Ok(token) => self.client(&server, token).changes().await.ok().flatten(),
                Err(_) => None,
            };
            let problem = self.refresh(&server).await.err();
            let problem = problem.as_ref().map(diagnostic);
            let reported = self.store.report_refresh(&server, problem.as_ref());
            self.note(&reported.await).await;
            let Some(changes) = changes else {
                tokio::time::sleep(self.refresh_every).await;
                continue;
            };
            let floor = match tokio::time::timeout(self.refresh_every, changed(changes)).await {
                Ok(false) => MAX_BACKOFF.min(self.refresh_every),
                Ok(true) | Err(_) => POLL_FLOOR,
            };
            tokio::time::sleep(floor).await;
        }
    }

    /// Refreshes `server` if its event types changed.
    async fn refresh(&self, server: &McpServer) -> Result<(), Error> {
        let statement = Statement::RefreshMcpServer {
            server: server.name.as_str().into(),
        };
        let token = self.store.token(server).await?;
        let offers = self.client(server, token).list().await;
        let offers = offers.map_err(|fault| fault.diagnostic())?;
        let offers: Vec<Offer> = offers.into_iter().map(offer).collect();
        let catalog = self.store.catalog().await?;
        if !catalog.attach(&statement, &offers)?.changes_nothing(server) {
            let caller = format!("mcp:{}", server.name);
            let (statements, offers) = ([statement], Offers::from([(0, offers)]));
            let ran = self.store.run(&caller, &statements, &offers).await;
            ran.map_err(|failure| failure.error)?;
            self.changed.send_replace(());
        }
        Ok(())
    }

    /// Listens until there's no point in trying again.
    async fn listen(self: Arc<Self>, mut listener: Listener) {
        let mut failures = 0;
        loop {
            let cursor = listener.cursor.clone();
            let went = self.connect(&mut listener).await;
            if listener.cursor != cursor {
                failures = 0;
            }
            let (status, problem) = match went {
                Ok(()) => (
                    Status::Reopening,
                    closed("the MCP server closed the stream"),
                ),
                Err(Trouble::Retry(problem)) => (Status::Retrying, problem),
                Err(Trouble::Stop(problem)) => (Status::Stopped, problem),
                Err(Trouble::Unwanted) => return,
            };
            self.report(&listener, status, Some(&problem)).await;
            if status == Status::Stopped {
                return;
            }
            // Jittered, so that a server that restarts doesn't meet every listener at once.
            let wait = MAX_BACKOFF.min(Duration::from_secs(1 << failures.min(6)));
            tokio::time::sleep(wait.mul_f64(0.5 + fastrand::f64() / 2.0)).await;
            failures += 1;
        }
    }

    /// Subscribes in the best way the server offers: push, then poll, then webhook.
    async fn connect(&self, listener: &mut Listener) -> Listening {
        let token = self.store.token(&listener.server).await?;
        let client = self.client(&listener.server, token);
        let mut events = client.list().await?.into_iter();
        let Some(event) = events.find(|event| event.name == listener.offered) else {
            let problem = Diagnostic::new("the MCP server no longer offers this event", None);
            return Err(Trouble::Stop(problem.code(SqlState::UNDEFINED_OBJECT)));
        };
        let offers = |mode: &str| event.delivery.iter().any(|offered| offered == mode);
        let (push, poll, webhook) = (offers("push"), offers("poll"), offers("webhook"));
        let subscription = Subscription {
            arguments: listener.server.arguments(&event.name),
            event,
        };
        if push {
            self.push(&client, &subscription, listener).await
        } else if poll {
            self.poll(&client, &subscription, listener).await
        } else if webhook {
            self.webhook(&client, &subscription, listener).await
        } else {
            let problem = "the MCP server offers no way to receive this event";
            let problem = Diagnostic::new(problem, None).code(SqlState::FEATURE_NOT_SUPPORTED);
            Err(Trouble::Stop(problem))
        }
    }

    async fn poll(
        &self,
        client: &Client,
        subscription: &Subscription,
        listener: &mut Listener,
    ) -> Listening {
        let mut listening = false;
        loop {
            let page = client
                .poll(subscription, listener.cursor.as_deref())
                .await?;
            let moved = !page.events.is_empty() || page.cursor != listener.cursor;
            let batch = Batch {
                events: page.events.into_iter().map(arrival).collect(),
                cursor: Some(page.cursor),
                gap: page.truncated,
            };
            self.receive(listener, batch).await?;
            if !listening {
                self.report(listener, Status::Listening, None).await;
                listening = true;
            }
            // `has_more` with nothing to show for it would spin.
            if !(page.has_more && moved) {
                let wait = Duration::from_millis(page.next_poll_ms);
                tokio::time::sleep(wait.max(POLL_FLOOR)).await;
            }
        }
    }

    async fn push(
        &self,
        client: &Client,
        subscription: &Subscription,
        listener: &mut Listener,
    ) -> Listening {
        let messages = client
            .stream(subscription, listener.cursor.as_deref())
            .await?;
        // Whatever arrives together is stored together.
        let mut messages = messages.ready_chunks(100);
        let mut silence = CONFIRM;
        let mut confirmed = false;
        while let Some(messages) = next(&mut messages, silence).await? {
            let mut batch = Batch::default();
            for message in messages {
                match Pushed::read(message?)? {
                    Pushed::Active {
                        cursor,
                        truncated,
                        heartbeat_ms,
                    } => {
                        // What came before the gap is stored first.
                        self.receive(listener, std::mem::take(&mut batch)).await?;
                        batch.cursor = cursor;
                        batch.gap = truncated;
                        confirmed = true;
                        silence = Duration::from_millis(heartbeat_ms.max(1000)) * 3;
                        self.report(listener, Status::Listening, None).await;
                    }
                    Pushed::Event { cursor, event } => {
                        batch.cursor = cursor.or(batch.cursor);
                        batch.events.push(arrival(event));
                    }
                    Pushed::Heartbeat { cursor } => batch.cursor = cursor.or(batch.cursor),
                    Pushed::Ended(trouble) => {
                        self.receive(listener, batch).await?;
                        return trouble.and_then(|()| ended(confirmed));
                    }
                    Pushed::Other => {}
                }
            }
            self.receive(listener, batch).await?;
        }
        ended(confirmed)
    }

    /// Stores `batch` and moves `listener` to its end.
    pub(crate) async fn receive(&self, listener: &mut Listener, batch: Batch) -> Listening {
        let cursor = batch
            .cursor
            .clone()
            .filter(|cursor| *cursor != listener.cursor);
        if batch.events.is_empty() && cursor.is_none() && !batch.gap {
            return Ok(());
        }
        if !self.store.receive(listener, batch).await? {
            return Err(Trouble::Unwanted);
        }
        if let Some(cursor) = cursor {
            listener.cursor = cursor;
        }
        Ok(())
    }

    /// The status is only for people to read, so losing one isn't worth stopping for.
    pub(crate) async fn report(
        &self,
        listener: &Listener,
        status: Status,
        problem: Option<&Diagnostic>,
    ) {
        let reported = self.store.report(listener, status, problem).await;
        self.note(&reported).await;
    }

    /// Notes whether the log could be reached.
    async fn note<T>(&self, went: &Result<T, Error>) {
        self.outage.lock().await.note(&self.store, went).await;
    }
}

fn closed(problem: &str) -> Diagnostic {
    Diagnostic::new(problem, None).code(SqlState::CONNECTION_FAILURE)
}

/// What it means that a stream ended, given whether the server confirmed it first.
fn ended(confirmed: bool) -> Listening {
    if confirmed {
        return Ok(());
    }
    let problem = closed("the MCP server closed the stream before it confirmed it");
    Err(Trouble::Retry(problem))
}

/// The MCP server that `statement` changes.
fn mcp_server(statement: &Statement) -> Option<&Name> {
    match statement {
        Statement::AttachMcpServer { server, .. }
        | Statement::RefreshMcpServer { server }
        | Statement::SetMcpToken { server, .. }
        | Statement::SetAutoRefresh { server, .. }
        | Statement::DetachMcpServer { server } => Some(server),
        _ => None,
    }
}

/// Waits until `messages` say that the event types changed. False if they end first.
async fn changed(mut messages: Messages) -> bool {
    while let Some(Ok(message)) = messages.next().await {
        if message["method"] == "notifications/events/list_changed" {
            return true;
        }
    }
    false
}

async fn next<S: futures_util::Stream + Unpin>(
    messages: &mut S,
    silence: Duration,
) -> Listening<Option<S::Item>> {
    let quiet = |_| Trouble::Retry(closed("the stream went quiet"));
    tokio::time::timeout(silence, messages.next())
        .await
        .map_err(quiet)
}

/// A message on a push stream.
enum Pushed {
    Active {
        cursor: Option<Option<String>>,
        truncated: bool,
        heartbeat_ms: u64,
    },
    Event {
        cursor: Option<Option<String>>,
        event: Value,
    },
    Heartbeat {
        cursor: Option<Option<String>>,
    },
    Ended(Listening),
    Other,
}

impl Pushed {
    fn read(mut message: Value) -> Result<Self, Fault> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Active {
            #[serde(default)]
            truncated: bool,
            heartbeat_ms: u64,
        }
        let malformed =
            |error| Fault::malformed(format!("the MCP server sent a malformed message: {error}"));
        let params = message["params"].take();
        Ok(match message["method"].as_str() {
            Some("notifications/events/active") => {
                let position = Position::deserialize(&params).map_err(malformed)?;
                let active = Active::deserialize(&params).map_err(malformed)?;
                Self::Active {
                    cursor: position.cursor,
                    truncated: active.truncated,
                    heartbeat_ms: active.heartbeat_ms,
                }
            }
            Some("notifications/events/event") => {
                let position = Position::deserialize(&params).map_err(malformed)?;
                Self::Event {
                    cursor: position.cursor,
                    event: params,
                }
            }
            Some("notifications/events/heartbeat") => {
                let position = Position::deserialize(&params).map_err(malformed)?;
                Self::Heartbeat {
                    cursor: position.cursor,
                }
            }
            Some("notifications/events/terminated") => {
                Self::Ended(Err(terminated(&params["error"])))
            }
            // An error notification is one event's trouble; the server keeps going.
            Some(_) => Self::Other,
            None => match answer(message) {
                Some(Ok(_)) => Self::Ended(Ok(())),
                Some(Err(fault)) => return Err(fault),
                None => Self::Other,
            },
        })
    }
}

/// The server ended a subscription. Unless access was taken away, subscribing again finds
/// out what's left of the event type.
pub(crate) fn terminated(error: &Value) -> Trouble {
    let message = error["message"].as_str().unwrap_or("no reason given");
    let message = format!("the MCP server ended the subscription: {message}");
    let problem = closed(&message);
    if error["code"] == rpc::FORBIDDEN {
        Trouble::Stop(problem.code(SqlState::INVALID_AUTHORIZATION))
    } else {
        Trouble::Retry(problem)
    }
}

/// `event`, an [`Occurrence`], or why it can't be read.
pub(crate) fn arrival(mut message: Value) -> Result<Arrival, Box<Skipped>> {
    // Postgres can't store NUL, and whoever writes a pull request's title could send one.
    replace_text(&mut message, "\0", "\u{fffd}");
    let event = match Occurrence::deserialize(&message) {
        Ok(event) => event,
        Err(error) => {
            return Err(Box::new(Skipped {
                id: message["eventId"].as_str().map(str::to_owned),
                code: SqlState::PROTOCOL_VIOLATION,
                reason: format!("it's malformed: {error}"),
                message,
            }));
        }
    };
    // A timestamp that can't be read is no reason to lose the event.
    let occurred_at = match Const::from_text(&event.timestamp, Type::Timestamptz) {
        Ok(Const::Timestamptz(at)) => Some(at),
        _ => None,
    };
    Ok(Arrival {
        id: event.event_id,
        occurred_at,
        data: event.data,
        message,
    })
}

fn offer(event: Descriptor) -> Offer {
    let input = &event.input_schema;
    let required: Vec<&Value> = input["required"].as_array().into_iter().flatten().collect();
    let properties = input["properties"].as_object().into_iter().flatten();
    let arguments = properties.map(|(name, _)| {
        let is_required = required.iter().any(|required| *required == name);
        (name.clone(), is_required)
    });
    Offer {
        arguments: arguments.collect(),
        columns: schema::columns(&event.payload_schema),
        name: event.name,
        description: event.description,
    }
}

/// The URL is stored in the log, so it can't carry a password.
fn check_url(url: &str) -> Result<(), String> {
    let parsed = Url::parse(url).map_err(|error| format!("'{url}' isn't a URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("'{url}' isn't an http or https URL"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("the URL can't hold a password: use TOKEN".to_owned());
    }
    Ok(())
}
