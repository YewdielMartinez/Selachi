//! Revision 1.2 request helpers of [`LinkService`]: `mention_query`, `schema_tree` and
//! `check_entity` (pure transport calls; Dronte answers from its local cache and never executes
//! SQL by itself).

use crate::message::{EntityReport, Mention, MentionCard, Message, SchemaConnection};
use crate::{LinkError, LinkService};

impl LinkService {
    /// Asks Dronte for the cards of a mention (`mention_query` → `mention_cards`). Never executes
    /// SQL: Dronte answers from its local cache (with `status: "denied"` / `"not_found"` when
    /// appropriate).
    pub fn mention_cards(&self, mention: Mention) -> Result<Vec<MentionCard>, LinkError> {
        match self.request(Message::MentionQuery { mention })? {
            Message::MentionCards { cards } => Ok(cards),
            other => Err(LinkError::UnexpectedReply(format!(
                "se esperaba mention_cards y llegó {other:?}"
            ))),
        }
    }

    /// Asks Dronte for the schema tree (`schema_tree` → `schema`). `connection` narrows it to one
    /// alias; `None` lists every allowed connection (never production).
    pub fn schema_tree(
        &self,
        connection: Option<String>,
    ) -> Result<Vec<SchemaConnection>, LinkError> {
        match self.request(Message::SchemaTree { connection })? {
            Message::Schema { connections } => Ok(connections),
            other => Err(LinkError::UnexpectedReply(format!(
                "se esperaba schema y llegó {other:?}"
            ))),
        }
    }

    /// Asks Dronte to compare an entity against its table (`check_entity` → `entity_report`).
    /// Never executes SQL.
    pub fn check_entity(
        &self,
        code: &str,
        language: &str,
        table: Option<String>,
        connection: Option<String>,
    ) -> Result<EntityReport, LinkError> {
        let reply = self.request(Message::CheckEntity {
            code: code.to_string(),
            language: language.to_string(),
            table,
            connection,
        })?;
        match reply {
            Message::EntityReport { table, issues } => Ok(EntityReport { table, issues }),
            other => Err(LinkError::UnexpectedReply(format!(
                "se esperaba entity_report y llegó {other:?}"
            ))),
        }
    }
}
