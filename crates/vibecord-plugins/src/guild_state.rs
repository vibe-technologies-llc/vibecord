use std::collections::HashMap;

use serde_json::{Value, json};
use vibecord_plugin_api::Snowflake;

use crate::permissions::{Member, server_permissions};

struct Guild {
    info: Value,
    own_roles: Option<Vec<Snowflake>>,
}

#[derive(Default)]
pub struct Guilds {
    known: HashMap<Snowflake, Guild>,
}

fn property<'a>(guild: &'a Value, key: &str) -> Option<&'a Value> {
    guild.get(key).or_else(|| guild.get("properties")?.get(key))
}

pub fn roles_of(member: &Value) -> Vec<Snowflake> {
    member
        .get("roles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Snowflake::from_json)
        .collect()
}

fn own_roles<'a>(
    own: Snowflake,
    members: impl IntoIterator<Item = &'a Value>,
) -> Option<Vec<Snowflake>> {
    members
        .into_iter()
        .find(|member| {
            Snowflake::field(member, "user_id").or_else(|| {
                member
                    .get("user")
                    .and_then(|user| Snowflake::field(user, "id"))
            }) == Some(own)
        })
        .map(roles_of)
}

impl Guilds {
    pub fn clear(&mut self) {
        self.known.clear();
    }

    pub fn learn(&mut self, own: Option<Snowflake>, guild: &Value, merged: Option<&Value>) {
        let Some(id) = Snowflake::field(guild, "id") else {
            return;
        };
        let known = self.known.entry(id).or_insert_with(|| Guild {
            info: json!({}),
            own_roles: None,
        });

        for key in ["owner_id", "roles"] {
            if let Some(value) = property(guild, key) {
                known.info[key] = value.clone();
            }
        }

        let members = [guild.get("members"), merged]
            .into_iter()
            .filter_map(|list| list?.as_array())
            .flatten();

        if let Some(roles) = own.and_then(|own| own_roles(own, members)) {
            known.own_roles = Some(roles);
        }
    }

    pub fn change_role(&mut self, data: &Value, deleted: bool) {
        let Some(guild) = Snowflake::field(data, "guild_id").and_then(|id| self.known.get_mut(&id))
        else {
            return;
        };
        let Some(role) = Snowflake::field(data, "role_id").or_else(|| {
            data.get("role")
                .and_then(|role| Snowflake::field(role, "id"))
        }) else {
            return;
        };
        let Some(roles) = guild.info.get_mut("roles").and_then(Value::as_array_mut) else {
            return;
        };

        roles.retain(|known| Snowflake::field(known, "id") != Some(role));

        if !deleted && let Some(role) = data.get("role") {
            roles.push(role.clone());
        }
    }

    pub fn update_member(&mut self, own: Snowflake, data: &Value) {
        let is_self = data
            .get("user")
            .and_then(|user| Snowflake::field(user, "id"))
            == Some(own);

        if is_self
            && let Some(guild) =
                Snowflake::field(data, "guild_id").and_then(|id| self.known.get_mut(&id))
        {
            guild.own_roles = Some(roles_of(data));
        }
    }

    pub fn server_permissions(&self, own: Snowflake, guild: Snowflake) -> Option<(u64, Member)> {
        let known = self.known.get(&guild)?;
        let owner = Snowflake::field(&known.info, "owner_id") == Some(own);

        if !owner {
            known.info.get("roles")?;
        }

        let member = Member {
            id: own,
            roles: if owner {
                known.own_roles.clone().unwrap_or_default()
            } else {
                known.own_roles.clone()?
            },
        };

        Some((server_permissions(&known.info, guild, &member), member))
    }
}
