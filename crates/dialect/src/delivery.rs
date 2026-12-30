//! Target types, targets and subscriptions in the catalog.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value as Json, json};

use crate::ast::{self, DeliverTo, InsertValue, Name, OptionDef, OptionValue, Retry, Statement};
use crate::bind::{self, constant};
use crate::bound::{self, View};
use crate::catalog::{Catalog, Change, EventType, Projection};
use crate::diagnostic::{Diagnostic, Location, Result};
use crate::print::{definition, event_name, ident};
use crate::types::{Const, Type};

/// Options as they were given, without the defaults.
pub type Options = Map<String, Json>;

#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub name: String,
    /// The target type's name.
    pub ty: String,
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Subscription {
    pub name: String,
    pub query: ast::Select,
    pub partition_by: Vec<String>,
    /// In seconds.
    pub coalesce_after: Option<u32>,
    pub max_attempts: u32,
    pub retry: Retry,
    pub deliver_to: String,
    pub options: Options,
    /// The options that aren't constants, each with the column of the event that has its value.
    pub option_columns: BTreeMap<String, String>,
    pub from_position: Option<u64>,
    /// The key that `DELIVER TO CURRENT` delivers to, of the subscription it was first a key
    /// of. All of this one's events go there.
    pub origin: Option<Origin>,
}

/// A key of a subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub subscription: String,
    pub key: String,
}

impl Subscription {
    /// The subscription its keys belong to: itself, unless it delivers to another's run.
    pub fn origin(&self) -> &str {
        let origin = self.origin.as_ref();
        origin.map_or(&self.name, |origin| &origin.subscription)
    }

    /// The options it sets, to a constant or from a column.
    fn set(&self) -> Vec<&String> {
        self.options
            .keys()
            .chain(self.option_columns.keys())
            .collect()
    }

    /// Its query, key and options, against `catalog` as it is now.
    pub fn bind(&self, catalog: &Catalog) -> Result<bound::Subscription> {
        let defs = catalog.subscription_options(&self.deliver_to).iter();
        let options = defs.filter_map(|def| {
            let column = self.option_columns.get(&def.name.value)?;
            Some((def, column.as_str().into()))
        });
        let options: Vec<(&OptionDef, Name)> = options.collect();
        if let Some(origin) = &self.origin {
            let key = Const::Text(origin.key.clone());
            let key = bound::Expr::new(bound::ExprKind::Const(key), Type::Text);
            return Ok(bound::Subscription {
                key: vec![key],
                ..bind::subscription(catalog, &self.query, &[], &options)?
            });
        }
        let names: Vec<Name> = self
            .partition_by
            .iter()
            .map(|n| n.as_str().into())
            .collect();
        bind::subscription(catalog, &self.query, &names, &options)
    }

    /// The payload of the catalog event that records it.
    pub fn to_json(&self) -> Json {
        let interval = |seconds: u32| Const::Interval(seconds.into()).to_json();
        json!({
            "name": self.name,
            "query": self.query.to_string(),
            "partition_by": self.partition_by,
            "deliver_to": self.deliver_to,
            "options": self.options,
            "option_columns": self.option_columns,
            "coalesce_after": self.coalesce_after.map(interval),
            "max_attempts": self.max_attempts,
            "retry_after": interval(self.retry.after),
            "retry_up_to": interval(self.retry.up_to),
            "from_position": self.from_position,
            "origin": self.origin.as_ref().map(|origin| &origin.subscription),
            "origin_key": self.origin.as_ref().map(|origin| &origin.key),
        })
    }

    /// The inverse of [`Self::to_json`].
    pub fn from_json(data: &Json) -> Option<Self> {
        let text = |key: &str| data[key].as_str().map(str::to_owned);
        let Statement::Select(query) = crate::parse(&text("query")?).ok()?.pop()? else {
            return None;
        };
        let partition_by = data["partition_by"].as_array().into_iter().flatten();
        let seconds = |key: &str| -> Option<u32> {
            match Const::from_text(data[key].as_str()?, Type::Interval).ok()? {
                Const::Interval(seconds) => seconds.try_into().ok(),
                _ => None,
            }
        };
        Some(Self {
            name: text("name")?,
            query,
            partition_by: partition_by
                .map(|name| name.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
            coalesce_after: match &data["coalesce_after"] {
                Json::Null => None,
                _ => Some(seconds("coalesce_after")?),
            },
            max_attempts: data["max_attempts"].as_u64()?.try_into().ok()?,
            retry: Retry {
                after: seconds("retry_after")?,
                up_to: seconds("retry_up_to")?,
            },
            deliver_to: text("deliver_to")?,
            options: data["options"].as_object()?.clone(),
            option_columns: serde_json::from_value(data["option_columns"].clone()).ok()?,
            from_position: data["from_position"].as_u64(),
            origin: text("origin")
                .zip(text("origin_key"))
                .map(|(subscription, key)| Origin { subscription, key }),
        })
    }
}

impl Catalog {
    pub fn target_type(&self, name: &Name) -> Result<&Arc<ast::TargetType>> {
        self.target_types
            .get(&name.value)
            .ok_or_else(|| unknown("target type", name, self.target_types.keys()))
    }

    pub fn target(&self, name: &Name) -> Result<&Arc<Target>> {
        let known = self.targets.keys();
        self.targets
            .get(&name.value)
            .ok_or_else(|| unknown("target", name, known))
    }

    pub fn subscription(&self, name: &Name) -> Result<&Arc<Subscription>> {
        let known = self.subscriptions.keys();
        self.subscriptions.get(&name.value).ok_or_else(|| {
            match self.projections.contains_key(&name.value) {
                true => Diagnostic::new(
                    format!("`{name}` is a projection, and only subscriptions have keys"),
                    name.at,
                ),
                false => unknown("subscription", name, known),
            }
        })
    }

    /// What a subscription to `target` can set.
    fn subscription_options(&self, target: &str) -> &[OptionDef] {
        &self.target_types[&self.targets[target].ty].subscription_options
    }

    /// Every option of a delivery to `target`, where `options` are the ones that are set.
    pub fn delivery_options(&self, target: &str, options: &Options) -> Result<Json, String> {
        let defs = self.subscription_options(target);
        match unset(defs, &options.keys().collect::<Vec<_>>()) {
            Some(name) => Err(format!(
                "the option `{name}` has to be set, and its column is NULL"
            )),
            None => Ok(filled(defs, options)),
        }
    }

    pub fn subscriptions(&self) -> impl Iterator<Item = &Arc<Subscription>> {
        self.subscriptions.values()
    }

    /// Checks a statement about a target type, a target or a subscription.
    pub(crate) fn delivery(&self, statement: &Statement) -> Result<Change> {
        match statement {
            Statement::CreateTargetType {
                if_not_exists,
                target_type,
            } => self.create_target_type(*if_not_exists, target_type),
            Statement::DropTargetType { target_type: name } => {
                let target_type = self.target_type(name)?;
                if let Some(target) = self.targets.values().find(|t| t.ty == name.value) {
                    return Err(in_use("target type", name, "the target", &target.name));
                }
                Ok(Change::DroppedTargetType(target_type.clone()))
            }
            Statement::CreateTarget {
                target: name,
                ty,
                options,
            } => {
                if self.targets.contains_key(&name.value) {
                    return Err(exists("target", name)
                        .hint(format!("`ALTER TARGET {name} OPTIONS (…)` changes it")));
                }
                let defs = &self.target_type(ty)?.target_options;
                Ok(Change::Target(Arc::new(Target {
                    name: name.value.clone(),
                    ty: ty.value.clone(),
                    options: self::options(defs, Options::new(), options, name.at)?,
                })))
            }
            Statement::AlterTarget {
                target: name,
                options,
            } => {
                let target = self.target(name)?;
                let defs = &self.target_types[&target.ty].target_options;
                let mut target = Target::clone(target);
                target.options = self::options(defs, target.options, options, name.at)?;
                Ok(Change::Target(Arc::new(target)))
            }
            Statement::DropTarget { target: name } => {
                let target = self.target(name)?;
                let mut subscriptions = self.subscriptions.values();
                if let Some(user) = subscriptions.find(|s| s.deliver_to == name.value) {
                    return Err(in_use("target", name, "the subscription", &user.name));
                }
                Ok(Change::DroppedTarget(target.clone()))
            }
            Statement::CreateSubscription(new) => {
                if self.subscriptions.contains_key(&new.name.value) {
                    return Err(exists("subscription", &new.name)
                        .hint("`ALTER SUBSCRIPTION … AS SELECT …` changes it"));
                }
                Ok(Change::Subscribed(Arc::new(self.subscribed(new)?)))
            }
            Statement::AlterSubscription(new) => {
                let current = self.subscription(&new.name)?;
                let after = self.subscribed(new)?;
                if after.origin != current.origin {
                    return Err(Diagnostic::new(
                        "`ALTER SUBSCRIPTION` can't change which key `DELIVER TO CURRENT` is",
                        new.name.at,
                    )
                    .hint("drop the subscription, and create it from the run it should go to"));
                }
                if after.bind(self)?.key != current.bind(self)?.key {
                    return Err(Diagnostic::new(
                        "`ALTER SUBSCRIPTION` can't change PARTITION BY: each key keeps its \
                         position",
                        new.name.at,
                    )
                    .hint("create another subscription for the new keys"));
                }
                Ok(Change::Subscribed(Arc::new(after)))
            }
            Statement::DropSubscription { subscription } => {
                let subscription = self.subscription(subscription)?;
                Ok(Change::Unsubscribed(subscription.clone()))
            }
            _ => unreachable!("Catalog::check sends only these"),
        }
    }

    fn create_target_type(&self, if_not_exists: bool, new: &ast::TargetType) -> Result<Change> {
        for defs in [&new.target_options, &new.subscription_options] {
            check_defs(defs)?;
        }
        let new = Arc::new(new.clone());
        let name = &new.name;
        let Some(current) = self.target_types.get(&name.value) else {
            return Ok(Change::TargetType(new));
        };
        if new.version == current.version && new != *current {
            return Err(Diagnostic::new(
                format!(
                    "version {} of the target type `{name}` has other options",
                    current.version
                ),
                name.at,
            )
            .hint(format!("to change it, use VERSION {}", current.version + 1)));
        }
        if new.version <= current.version {
            // A worker that isn't upgraded yet declares an older version.
            return if if_not_exists {
                Ok(Change::Kept(current.clone()))
            } else {
                Err(exists("target type", name)
                    .hint(format!("to change it, use VERSION {}", current.version + 1)))
            };
        }
        for target in self.targets.values().filter(|t| t.ty == name.value) {
            still_fits(
                &current.target_options,
                &new.target_options,
                &target.options.keys().collect::<Vec<_>>(),
            )
            .map_err(|problem| breaks("target", &target.name, &problem, name.at))?;
            let users = self.subscriptions.values();
            for user in users.filter(|s| s.deliver_to == target.name) {
                let (old, new) = (&current.subscription_options, &new.subscription_options);
                still_fits(old, new, &user.set())
                    .map_err(|problem| breaks("subscription", &user.name, &problem, name.at))?;
            }
        }
        Ok(Change::TargetType(new))
    }

    fn subscribed(&self, new: &ast::Subscription) -> Result<Subscription> {
        bind::subscription(self, &new.query, &new.partition_by, &[])?;
        for (n, name) in new.partition_by.iter().enumerate() {
            if new.partition_by[..n].contains(name) {
                return Err(Diagnostic::new(
                    format!("`{name}` is listed twice"),
                    name.at,
                ));
            }
        }
        let (target, inherited, origin) = match &new.deliver_to {
            DeliverTo::Target(target) => (self.target(target)?, Options::new(), None),
            DeliverTo::Current(None) => {
                return Err(Diagnostic::new(
                    "`DELIVER TO CURRENT` works only in a run that a subscription started",
                    new.name.at,
                )
                .hint("name a target: `SHOW TARGETS` lists them"));
            }
            DeliverTo::Current(Some(run)) => {
                let running = self.subscription(&run.subscription.as_str().into())?;
                let origin = running.origin.clone().unwrap_or_else(|| Origin {
                    subscription: run.subscription.clone(),
                    key: run.key.clone(),
                });
                let target = &self.targets[&running.deliver_to];
                (target, run.options.clone(), Some(origin))
            }
        };
        let defs = self.subscription_options(&target.name);
        let mut options = inherited;
        // An ALTER since the run started can have moved its subscription to another target.
        options.retain(|name, _| defs.iter().any(|def| def.name.value == *name));
        let mut columns = Vec::new();
        for (def, value) in declared(defs, &new.options)? {
            match value {
                OptionValue::Constant(value) => set(&mut options, def, value)?,
                OptionValue::Column(column) => {
                    options.shift_remove(&def.name.value);
                    columns.push((def, column.clone()));
                }
            }
        }
        bind::subscription(self, &new.query, &new.partition_by, &columns)?;
        if new.coalesce_after.is_some()
            && let Some((def, column)) = columns.iter().find(|(_, c)| !new.partition_by.contains(c))
        {
            return Err(Diagnostic::new(
                format!(
                    "`{}` can't use `{column}`: with COALESCE AFTER, one delivery can have \
                     several values of it",
                    def.name
                ),
                column.at,
            )
            .hint("only a PARTITION BY column is the same for all of a delivery's events"));
        }
        let columns = columns.iter();
        let subscription = Subscription {
            name: new.name.value.clone(),
            query: new.query.clone(),
            partition_by: new.partition_by.iter().map(|n| n.value.clone()).collect(),
            coalesce_after: new.coalesce_after,
            max_attempts: new.max_attempts,
            retry: new.retry,
            deliver_to: target.name.clone(),
            options,
            option_columns: columns
                .map(|(def, column)| (def.name.value.clone(), column.value.clone()))
                .collect(),
            from_position: new.from_position,
            origin,
        };
        has_required(defs, &subscription.set(), new.name.at)?;
        Ok(subscription)
    }

    /// The part of `view` that the catalog holds.
    pub(crate) fn rows(&self, view: View) -> Vec<Vec<Const>> {
        let text = |text: &str| Const::Text(text.to_owned());
        let texts = |texts: &mut dyn Iterator<Item = &String>| {
            Const::Array(texts.map(|item| text(item)).collect())
        };
        let sources = |query: &ast::Select| {
            let sources = query.sources();
            Const::Array(sources.map(|s| Const::Text(s.to_string())).collect())
        };
        match view {
            View::McpServers | View::Keys | View::Deliveries => Vec::new(),
            View::Events => {
                let row = |event: &Arc<EventType>| {
                    let version = event.latest();
                    vec![
                        text(&event.name),
                        Const::Int(version.number.into()),
                        Const::Text(definition(event)),
                    ]
                };
                self.events().map(row).collect()
            }
            View::Projections => {
                let row = |projection: &Arc<Projection>| {
                    vec![
                        text(&projection.name),
                        Const::Int(projection.version.into()),
                        Const::Text(projection.query.to_string()),
                        sources(&projection.query),
                    ]
                };
                self.projections.values().map(row).collect()
            }
            View::TargetTypes => {
                let row = |target_type: &Arc<ast::TargetType>| {
                    let definition = Statement::CreateTargetType {
                        if_not_exists: false,
                        target_type: ast::TargetType::clone(target_type),
                    };
                    vec![
                        text(&target_type.name.value),
                        Const::Int(target_type.version.into()),
                        Const::Text(definition.to_string()),
                    ]
                };
                self.target_types.values().map(row).collect()
            }
            View::Targets => {
                let row = |target: &Arc<Target>| {
                    let defs = &self.target_types[&target.ty].target_options;
                    let users = self.subscriptions.values();
                    let users = users.filter(|s| s.deliver_to == target.name);
                    vec![
                        text(&target.name),
                        text(&target.ty),
                        Const::Json(filled(defs, &target.options)),
                        texts(&mut users.map(|user| &user.name)),
                    ]
                };
                self.targets.values().map(row).collect()
            }
            View::Subscriptions => {
                let row = |subscription: &Arc<Subscription>| {
                    let defs = self.subscription_options(&subscription.deliver_to);
                    let quiet = subscription.coalesce_after;
                    let origin = |part: fn(&Origin) -> &String| {
                        let origin = subscription.origin.as_ref();
                        origin.map_or(Const::Null, |origin| text(part(origin)))
                    };
                    vec![
                        text(&subscription.name),
                        Const::Text(subscription.query.to_string()),
                        sources(&subscription.query),
                        texts(&mut subscription.partition_by.iter()),
                        quiet.map_or(Const::Null, |seconds| Const::Interval(seconds.into())),
                        Const::Int(subscription.max_attempts.into()),
                        Const::Interval(subscription.retry.after.into()),
                        Const::Interval(subscription.retry.up_to.into()),
                        text(&subscription.deliver_to),
                        Const::Json(filled(defs, &subscription.options)),
                        Const::Json(json!(subscription.option_columns)),
                        origin(|origin| &origin.subscription),
                        origin(|origin| &origin.key),
                    ]
                };
                self.subscriptions.values().map(row).collect()
            }
        }
    }
}

/// `given` on top of `options`, checked against `defs`. NULL takes an option away.
fn options(
    defs: &[OptionDef],
    mut options: Options,
    given: &[(Name, InsertValue)],
    at: Option<Location>,
) -> Result<Options> {
    for (def, value) in declared(defs, given)? {
        set(&mut options, def, value)?;
    }
    has_required(defs, &options.keys().collect::<Vec<_>>(), at)?;
    Ok(options)
}

/// What `given` sets, each with its option in `defs`.
fn declared<'a, T>(
    defs: &'a [OptionDef],
    given: &'a [(Name, T)],
) -> Result<Vec<(&'a OptionDef, &'a T)>> {
    let mut found = Vec::new();
    for (n, (name, value)) in given.iter().enumerate() {
        if given[..n].iter().any(|(other, _)| other == name) {
            return Err(Diagnostic::new(format!("`{name}` is set twice"), name.at));
        }
        let Some(def) = defs.iter().find(|def| def.name == *name) else {
            let known = defs.iter().map(|def| def.name.value.as_str());
            return Err(
                Diagnostic::new(format!("there's no option `{name}`"), name.at).did_you_mean(
                    &name.value,
                    known,
                    ident,
                ),
            );
        };
        found.push((def, value));
    }
    Ok(found)
}

fn set(options: &mut Options, def: &OptionDef, value: &InsertValue) -> Result<()> {
    let name = &def.name.value;
    match typed(def, value)? {
        Some(value) => drop(options.insert(name.clone(), value)),
        None => drop(options.shift_remove(name)),
    }
    Ok(())
}

fn has_required(defs: &[OptionDef], set: &[&String], at: Option<Location>) -> Result<()> {
    match unset(defs, set) {
        Some(name) => Err(Diagnostic::new(
            format!("the option `{name}` has to be set"),
            at,
        )),
        None => Ok(()),
    }
}

/// `value` as `def`'s type. `None` if it's NULL.
fn typed(def: &OptionDef, value: &InsertValue) -> Result<Option<Json>> {
    let (name, ty) = (&def.name, def.ty);
    let value = constant(value, ty)
        .map_err(|problem| Diagnostic::new(format!("`{name}` is {ty}: {problem}"), name.at))?;
    Ok(value.to_json())
}

/// A required option that isn't in `set`.
fn unset<'a>(defs: &'a [OptionDef], set: &[&String]) -> Option<&'a Name> {
    let mut required = defs
        .iter()
        .filter(|def| def.not_null && def.default.is_none());
    let missing = required.find(|def| !set.contains(&&def.name.value));
    missing.map(|def| &def.name)
}

/// Every option of `defs`, with its default where `options` leaves it out.
fn filled(defs: &[OptionDef], options: &Options) -> Json {
    let value = |def: &OptionDef| {
        let given = options.get(&def.name.value).cloned();
        let default = || typed(def, def.default.as_ref()?).expect("check_defs");
        (
            def.name.value.clone(),
            given.or_else(default).unwrap_or_default(),
        )
    };
    Json::Object(defs.iter().map(value).collect())
}

fn check_defs(defs: &[OptionDef]) -> Result<()> {
    for (n, def) in defs.iter().enumerate() {
        let name = &def.name;
        if defs[..n].iter().any(|other| other.name == *name) {
            return Err(Diagnostic::new(
                format!("`{name}` is declared twice"),
                name.at,
            ));
        }
        if let Some(default) = &def.default
            && typed(def, default)?.is_none()
            && def.not_null
        {
            return Err(Diagnostic::new(
                format!("`{name}` is NOT NULL, so its DEFAULT can't be NULL"),
                name.at,
            ));
        }
    }
    Ok(())
}

/// Fails unless the options in `set`, which are `old`'s, mean the same under `new`.
fn still_fits(old: &[OptionDef], new: &[OptionDef], set: &[&String]) -> Result<(), String> {
    let ty = |defs: &[OptionDef], name: &str| {
        defs.iter()
            .find(|def| def.name.value == name)
            .map(|def| def.ty)
    };
    let changed = set.iter().find(|name| ty(old, name) != ty(new, name));
    if let Some(name) = changed {
        return Err(format!("it sets `{}`, which would change", ident(name)));
    }
    match unset(new, set) {
        Some(name) => Err(format!("it doesn't set `{name}`, which would be NOT NULL")),
        None => Ok(()),
    }
}

pub(crate) fn unknown<'a>(
    kind: &str,
    name: &Name,
    known: impl IntoIterator<Item = &'a String>,
) -> Diagnostic {
    let printed = event_name(&name.value);
    Diagnostic::new(format!("there's no {kind} `{printed}`"), name.at).did_you_mean(
        &name.value,
        known.into_iter().map(String::as_str),
        event_name,
    )
}

pub(crate) fn exists(kind: &str, name: &Name) -> Diagnostic {
    let printed = event_name(&name.value);
    Diagnostic::new(format!("the {kind} `{printed}` already exists"), name.at)
}

pub(crate) fn in_use(kind: &str, name: &Name, by: &str, user: &str) -> Diagnostic {
    let (name_, user) = (event_name(&name.value), event_name(user));
    Diagnostic::new(format!("{by} `{user}` uses the {kind} `{name_}`"), name.at)
}

pub(crate) fn breaks(kind: &str, name: &str, problem: &str, at: Option<Location>) -> Diagnostic {
    let name = event_name(name);
    Diagnostic::new(
        format!("this would break the {kind} `{name}`: {problem}"),
        at,
    )
}
