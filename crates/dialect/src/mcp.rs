//! Attached MCP servers in the catalog, and which event types attaching one defines.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Map, Value as Json};

use crate::ast::{
    ColumnDef, InsertValue, Listen, Literal, Name, Schema, SelectItem, Statement, Upcast,
};
use crate::catalog::{Catalog, EventType, writable};
use crate::diagnostic::{Diagnostic, Result};
use crate::lower::is_name;
use crate::print::{event_name, ident};
use crate::sqlstate::SqlState;

#[derive(Debug, Clone, PartialEq)]
pub struct McpServer {
    pub name: String,
    pub url: String,
    /// What its `ATTACH` asked for; empty for everything.
    pub listen: Vec<Listen>,
    /// The event types it listens to, by the server's names for them.
    pub events: Vec<String>,
    /// Whether it's sent a token. The catalog doesn't know which.
    pub has_token: bool,
    /// Whether the layer reads its event types again when they change.
    pub auto_refresh: bool,
}

/// An event type an MCP server offers.
#[derive(Debug, Clone)]
pub struct Offer {
    pub name: String,
    pub description: Option<String>,
    pub columns: Vec<ColumnDef>,
    /// The subscription arguments it takes, and whether each is required.
    pub arguments: Vec<(String, bool)>,
}

/// What attaching or refreshing a server changes.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub server: Arc<McpServer>,
    /// The `CREATE EVENT` and `ALTER EVENT` statements its event types need first.
    pub events: Vec<Statement>,
}

impl Attachment {
    /// Whether it leaves `server` with the event types it already has.
    pub fn changes_nothing(&self, server: &McpServer) -> bool {
        let named = |server: &McpServer| server.events.iter().cloned().collect::<BTreeSet<_>>();
        self.events.is_empty() && named(&self.server) == named(server)
    }
}

impl McpServer {
    /// The event that `offered`, one of the server's event types, becomes.
    pub fn event(&self, offered: &str) -> String {
        format!("{}.{offered}", self.name)
    }

    /// The arguments to subscribe to `offered` with.
    pub fn arguments(&self, offered: &str) -> Map<String, Json> {
        let listen = self.listen.iter().find(|l| l.event.value == offered);
        let arguments = listen.map_or(&[][..], |listen| &listen.arguments);
        let arguments = arguments.iter();
        arguments.map(|(n, v)| (n.value.clone(), json(v))).collect()
    }

    /// The `ATTACH` statement that describes it, without its token.
    pub fn definition(&self) -> Statement {
        Statement::AttachMcpServer {
            server: Name::from(self.name.as_str()),
            url: self.url.clone(),
            listen: self.listen.clone(),
            token: None,
            auto_refresh: self.auto_refresh,
        }
    }

    /// The inverse of [`Self::definition`], given the event types it listens to. It has a token
    /// if `definition` does.
    pub fn from_definition(definition: Statement, events: Vec<String>) -> Option<Self> {
        match definition {
            Statement::AttachMcpServer {
                server,
                url,
                listen,
                token,
                auto_refresh,
            } => Some(Self {
                name: server.value,
                url,
                listen,
                events,
                has_token: token.is_some(),
                auto_refresh,
            }),
            _ => None,
        }
    }
}

impl Catalog {
    pub fn server(&self, name: &Name) -> Result<&Arc<McpServer>> {
        self.servers.get(&name.value).ok_or_else(|| {
            let printed = event_name(&name.value);
            Diagnostic::new(format!("no MCP server `{printed}` is attached"), name.at).did_you_mean(
                &name.value,
                self.servers.keys().map(String::as_str),
                event_name,
            )
        })
    }

    /// The server `statement` attaches or alters, before its event types are read.
    pub fn attaching(&self, statement: &Statement) -> Result<McpServer> {
        if let Statement::SetMcpToken { server, .. } = statement {
            return Ok(McpServer {
                has_token: true,
                ..McpServer::clone(self.server(server)?)
            });
        }
        if let Statement::SetAutoRefresh { server, on } = statement {
            return Ok(McpServer {
                auto_refresh: *on,
                ..McpServer::clone(self.server(server)?)
            });
        }
        if let Statement::RefreshMcpServer { server } = statement {
            return self.server(server).map(|server| McpServer::clone(server));
        }
        let Some(new) = McpServer::from_definition(statement.clone(), Vec::new()) else {
            return Err(Diagnostic::new("this statement attaches nothing", None));
        };
        let Statement::AttachMcpServer { server, listen, .. } = statement else {
            unreachable!("from_definition takes only ATTACH");
        };
        writable(server)?;
        if self.servers.contains_key(&new.name) {
            let printed = event_name(&new.name);
            return Err(
                Diagnostic::new(format!("`{printed}` is already attached"), server.at).hint(
                    format!(
                        "`ALTER MCP SERVER {printed} REFRESH` reads its event types again; to \
                         change what it listens to, detach it first"
                    ),
                ),
            );
        }
        for (n, one) in listen.iter().enumerate() {
            if listen[..n].iter().any(|other| other.event == one.event) {
                let event = event_name(&one.event.value);
                return Err(Diagnostic::new(
                    format!("`{event}` is listed twice"),
                    one.event.at,
                ));
            }
        }
        Ok(new)
    }

    /// Checks `statement` against the event types its server offers.
    pub fn attach(&self, statement: &Statement, offers: &[Offer]) -> Result<Attachment> {
        let mut server = self.attaching(statement)?;
        let chosen: Vec<&Offer> = if server.listen.is_empty() {
            let every = |offer| require(offer, &[], None).map(|()| offer);
            offers.iter().map(every).collect::<Result<_>>()?
        } else {
            let listen = server.listen.iter();
            listen
                .map(|one| chosen(one, offers))
                .collect::<Result<_>>()?
        };
        if chosen.is_empty() {
            return Err(Diagnostic::new("the MCP server offers no events", None));
        }
        server.events = chosen.iter().map(|offer| offer.name.clone()).collect();
        let events = chosen.iter().map(|offer| {
            let name = server.event(&offer.name);
            if name.split('.').all(is_name) {
                Ok(self.define(&name, offer))
            } else {
                Err(Diagnostic::new(
                    format!("the MCP server's `{}` can't be an event name", offer.name),
                    None,
                )
                .hint("choose the others with LISTEN"))
            }
        });
        let events: Vec<Option<Statement>> = events.collect::<Result<_>>()?;
        Ok(Attachment {
            server: Arc::new(server),
            events: events.into_iter().flatten().collect(),
        })
    }

    /// The statement that gives the event `name` the columns of `offer`, if it needs one.
    /// They're all nullable, so `SELECT *` can read any older version as the new one.
    fn define(&self, name: &str, offer: &Offer) -> Option<Statement> {
        let event = Name::from(name);
        let schema = |version| Schema {
            version,
            columns: offer.columns.clone(),
            unique: Vec::new(),
            description: offer.description.clone(),
        };
        let Ok(existing) = self.event(&event) else {
            let version = self.dropped.get(name).map_or(1, |last| last + 1);
            return Some(Statement::CreateEvent {
                event,
                schema: schema(version),
            });
        };
        let last = existing.latest();
        if matches(existing, offer) {
            return None;
        }
        Some(Statement::AddVersion {
            event,
            schema: schema(last.number + 1),
            upcast: Some(Upcast {
                from: last.number,
                items: vec![SelectItem::Wildcard],
            }),
        })
    }

    /// Fails if an attached server defines `event`.
    pub(crate) fn not_attached(&self, event: &Name) -> Result<()> {
        let mut servers = self.servers.values();
        let owner = servers.find(|s| s.events.iter().any(|e| s.event(e) == event.value));
        let Some(server) = owner else {
            return Ok(());
        };
        let (event_name, server) = (event_name(&event.value), event_name(&server.name));
        Err(Diagnostic::new(
            format!("the MCP server `{server}` defines `{event_name}`"),
            event.at,
        )
        .hint(format!(
            "`ALTER MCP SERVER {server} REFRESH` reads its event types again"
        )))
    }
}

/// Whether the latest version of `event` already is `offer`.
fn matches(event: &EventType, offer: &Offer) -> bool {
    let latest = event.latest();
    latest.unique.is_empty()
        && (offer.description.is_none() || latest.description == offer.description)
        && latest.columns.len() == offer.columns.len()
        && offer.columns.iter().all(|new| {
            latest
                .column(&new.name.value)
                .is_some_and(|old| old.ty == new.ty && !old.not_null && old.check.is_none())
        })
}

/// The offer `listen` names, checked against its arguments.
fn chosen<'a>(listen: &Listen, offers: &'a [Offer]) -> Result<&'a Offer> {
    let wrote = &listen.event;
    let offer = offers.iter().find(|offer| offer.name == wrote.value);
    let offer = offer.ok_or_else(|| {
        let printed = event_name(&wrote.value);
        Diagnostic::new(format!("the MCP server offers no `{printed}`"), wrote.at)
            .code(SqlState::UNDEFINED_OBJECT)
            .did_you_mean(
                &wrote.value,
                offers.iter().map(|offer| offer.name.as_str()),
                event_name,
            )
    })?;
    require(offer, &listen.arguments, wrote.at)?;
    for (n, (name, _)) in listen.arguments.iter().enumerate() {
        if listen.arguments[..n].iter().any(|(other, _)| other == name) {
            return Err(Diagnostic::new(format!("`{name}` is set twice"), name.at));
        }
        if !offer
            .arguments
            .iter()
            .any(|(known, _)| *known == name.value)
        {
            let printed = event_name(&offer.name);
            return Err(
                Diagnostic::new(format!("`{printed}` takes no `{name}`"), name.at).did_you_mean(
                    &name.value,
                    offer.arguments.iter().map(|(known, _)| known.as_str()),
                    ident,
                ),
            );
        }
    }
    Ok(offer)
}

fn require(
    offer: &Offer,
    given: &[(Name, InsertValue)],
    at: Option<crate::diagnostic::Location>,
) -> Result<()> {
    let mut required = offer.arguments.iter().filter(|(_, required)| *required);
    let missing = required.find(|(name, _)| !given.iter().any(|(n, _)| n.value == *name));
    let Some((name, _)) = missing else {
        return Ok(());
    };
    let (event, name) = (event_name(&offer.name), ident(name));
    Err(
        Diagnostic::new(format!("`{event}` needs the argument `{name}`"), at)
            .hint(format!("write `LISTEN {event} ({name} = …)`")),
    )
}

fn json(value: &InsertValue) -> Json {
    let literal = |literal: &Literal| match literal {
        Literal::Null => Json::Null,
        Literal::Bool(value) => (*value).into(),
        Literal::Int(value) => (*value).into(),
        Literal::Float(value) => (*value).into(),
        Literal::String(value) => value.as_str().into(),
    };
    match value {
        InsertValue::Literal(value) => literal(value),
        InsertValue::Array(items) => items.iter().map(literal).collect(),
    }
}
