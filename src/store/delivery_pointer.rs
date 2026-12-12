//! The per-dispatch pointer a delivery prompt names. `delivery_attempts` is
//! immutable, so the nonce lives on the attempt's mutable state row: a lease
//! sets it, a requeue clears it, and every re-dispatch is a new attempt with a
//! new one.
use super::*;

const COLUMNS: [(&str, &str); 2] = [
    (
        "pointer_nonce",
        "ALTER TABLE delivery_attempt_state ADD COLUMN pointer_nonce TEXT",
    ),
    (
        "pointer_presented_at_ms",
        "ALTER TABLE delivery_attempt_state ADD COLUMN pointer_presented_at_ms INTEGER",
    ),
];

/// Adds only what is missing, so a retry after any interruption converges.
pub(super) fn add_columns(connection: &Connection) -> Result<(), StoreError> {
    for (name, ddl) in COLUMNS {
        let present: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('delivery_attempt_state') WHERE name = ?1)",
            [name],
            |row| row.get(0),
        )?;
        if !present {
            connection.execute_batch(ddl)?;
        }
    }
    Ok(())
}

pub(super) fn add_hold_cause(connection: &Connection) -> Result<(), StoreError> {
    let present: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('delivery_attempt_state') WHERE name = 'hold_cause')",
        [], |row| row.get(0),
    )?;
    if !present {
        connection.execute_batch("ALTER TABLE delivery_attempt_state ADD COLUMN hold_cause TEXT CHECK (hold_cause IS NULL OR hold_cause = 'confirmation_missing')")?;
    }
    Ok(())
}

/// What a lease writes for a new attempt's nonce. SQLite's randomness keeps the
/// draw inside the lease transaction; the nonce need not be secret, because the
/// hook still compares the whole prompt.
pub(super) const NEW_NONCE_SQL: &str = "lower(hex(randomblob(4)))";

/// The durable facts a pointer prompt is rendered from, beyond its envelope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeliveryPointer {
    pub nonce: String,
    /// A prompt hook already attested this dispatch.
    pub presented: bool,
    /// The person wrote the message, from their own address or an envoy of it.
    pub from_person: bool,
}

impl StateTransaction<'_> {
    /// The attempt's pointer, or `None` when it has no nonce: it was leased
    /// before pointers existed, or it was requeued.
    pub(crate) fn delivery_pointer(
        &self,
        namespace: &StateNamespace,
        attempt_id: &crate::DeliveryAttemptId,
    ) -> Result<Option<DeliveryPointer>, StoreError> {
        let row = self
            .transaction
            .query_row(
                "SELECT s.pointer_nonce, s.pointer_presented_at_ms IS NOT NULL, m.author_address_id
                 FROM delivery_attempt_state s
                 JOIN delivery_attempts a USING (
                     session_socket_id, worktree_id, attempt_id, address_id
                 )
                 JOIN mailbox_deliveries d USING (
                     session_socket_id, worktree_id, delivery_id, address_id
                 )
                 JOIN collaboration_messages m USING (
                     session_socket_id, worktree_id, message_id
                 )
                 WHERE s.session_socket_id = ?1 AND s.worktree_id = ?2 AND s.attempt_id = ?3
                   AND s.pointer_nonce IS NOT NULL",
                params![
                    namespace.session_socket_id,
                    namespace.space_id.as_str(),
                    attempt_id.as_str()
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((nonce, presented, author)) = row else {
            return Ok(None);
        };
        Ok(Some(DeliveryPointer {
            nonce,
            presented,
            from_person: self
                .operator_projection_addresses(namespace)?
                .contains(&author),
        }))
    }

    /// The pointers of this session's attempts that dispatch left held.
    pub(crate) fn held_pointers_for_session(
        &self,
        namespace: &StateNamespace,
        agent_session_id: &crate::AgentSessionId,
    ) -> Result<Vec<String>, StoreError> {
        let mut statement = self.transaction.prepare(
            "SELECT s.pointer_nonce
             FROM delivery_attempt_state s
             JOIN delivery_attempts a USING (
                 session_socket_id, worktree_id, attempt_id, address_id
             )
             WHERE s.session_socket_id = ?1 AND s.worktree_id = ?2
               AND a.agent_session_id = ?3 AND s.state = 'held'
               AND s.hold_cause IS NOT 'confirmation_missing'
               AND s.pointer_nonce IS NOT NULL
             ORDER BY a.created_at_ms",
        )?;
        statement
            .query_map(
                params![
                    namespace.session_socket_id,
                    namespace.space_id.as_str(),
                    agent_session_id.as_str()
                ],
                |row| row.get(0),
            )?
            .collect::<Result<Vec<String>, _>>()
            .map_err(StoreError::from)
    }

    pub(crate) fn confirmation_hold(
        &self,
        namespace: &StateNamespace,
        attempt: &crate::DeliveryAttemptId,
    ) -> Result<bool, StoreError> {
        Ok(self.transaction.query_row(
            "SELECT hold_cause IS 'confirmation_missing' FROM delivery_attempt_state
             WHERE session_socket_id = ?1 AND worktree_id = ?2 AND attempt_id = ?3",
            params![
                namespace.session_socket_id,
                namespace.space_id.as_str(),
                attempt.as_str()
            ],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn hold_unconfirmed_delivery(
        &mut self,
        namespace: &StateNamespace,
        attempt: &crate::DeliveryAttemptId,
        reason: &str,
        attribution: &MutationAttribution,
    ) -> Result<bool, StoreError> {
        if !matches!(
            self.delivery_attempt_state(namespace, attempt)?,
            DeliveryState::Dispatching | DeliveryState::Submitted
        ) {
            return Ok(false);
        }
        self.transition_delivery_attempt(namespace, attempt, DeliveryState::Held, attribution)?;
        self.transaction.execute(
            "UPDATE delivery_attempt_state SET hold_cause = 'confirmation_missing'
             WHERE session_socket_id = ?1 AND worktree_id = ?2 AND attempt_id = ?3",
            params![
                namespace.session_socket_id,
                namespace.space_id.as_str(),
                attempt.as_str()
            ],
        )?;
        self.open_delivery_attempt_attention(namespace, attempt, reason, attribution)?;
        Ok(true)
    }

    /// Records the one presentation a hook attests. Later ones find it set.
    pub(crate) fn mark_pointer_presented(
        &mut self,
        namespace: &StateNamespace,
        attempt_id: &crate::DeliveryAttemptId,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        self.transaction.execute(
            "UPDATE delivery_attempt_state SET pointer_presented_at_ms = ?4
             WHERE session_socket_id = ?1 AND worktree_id = ?2 AND attempt_id = ?3
               AND pointer_presented_at_ms IS NULL",
            params![
                namespace.session_socket_id,
                namespace.space_id.as_str(),
                attempt_id.as_str(),
                to_i64(now_ms)?
            ],
        )?;
        let state = self.delivery_attempt_state(namespace, attempt_id)?;
        if matches!(state, DeliveryState::Dispatching | DeliveryState::Submitted)
            || (state == DeliveryState::Held && self.confirmation_hold(namespace, attempt_id)?)
        {
            let session = self.transaction.query_row(
                "SELECT agent_session_id FROM delivery_attempts
                 WHERE session_socket_id = ?1 AND worktree_id = ?2 AND attempt_id = ?3",
                params![
                    namespace.session_socket_id,
                    namespace.space_id.as_str(),
                    attempt_id.as_str()
                ],
                |row| row.get::<_, String>(0),
            )?;
            let attribution =
                MutationAttribution::new(ActorKind::Plugin, "namedrop-prompt-hook", now_ms);
            if state == DeliveryState::Dispatching {
                self.transition_delivery_attempt(
                    namespace,
                    attempt_id,
                    DeliveryState::Submitted,
                    &attribution,
                )?;
            }
            self.ensure_delivery_attempt_acknowledged(
                namespace,
                attempt_id,
                &crate::AgentSessionId::new(session),
                &attribution,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmation_timeout_cannot_hold_an_attempt_after_its_receipt() {
        for settled in [false, true] {
            let mut connection = Connection::open_in_memory().unwrap();
            initialize_schema(&mut connection, Path::new("unused-test-state")).unwrap();
            let history = include_str!("../../tests/fixtures/schema6/common.sql").replace(
                "INSERT INTO delivery_attempt_state VALUES",
                "INSERT INTO delivery_attempt_state (session_socket_id, worktree_id, attempt_id, address_id, state, active) VALUES",
            );
            connection.execute_batch(&history).unwrap();
            connection.execute_batch("DELETE FROM attention_items; UPDATE delivery_attempt_state SET state='submitted', active=1; UPDATE mailbox_deliveries SET state='submitted';").unwrap();
            let mut store = StateStore {
                connection,
                state_directory: PathBuf::new(),
                read_only: false,
            };
            let namespace = StateNamespace::for_space("test-schema-socket", "home");
            let attempt = crate::DeliveryAttemptId::new("attempt");
            let at = MutationAttribution::new(ActorKind::Plugin, "test", 200);
            store
                .transaction(|tx| {
                    tx.acknowledge_delivery_attempt(
                        &namespace,
                        &attempt,
                        "receipt",
                        &crate::AgentSessionId::new("worker-session"),
                        &at,
                    )?;
                    if settled {
                        tx.transition_delivery_attempt(
                            &namespace,
                            &attempt,
                            DeliveryState::Settled,
                            &at,
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            let before = store
                .transaction(|tx| {
                    Ok((
                        tx.unresolved_attention_items(&namespace)?.len(),
                        tx.transaction.query_row(
                            "SELECT COUNT(*) FROM transition_facts",
                            [],
                            |row| row.get::<_, i64>(0),
                        )?,
                    ))
                })
                .unwrap();
            store
                .transaction(|tx| {
                    tx.hold_unconfirmed_delivery(
                        &namespace,
                        &attempt,
                        "late transport failure",
                        &at,
                    )?;
                    assert_eq!(
                        tx.delivery_attempt_state(&namespace, &attempt)?,
                        if settled {
                            DeliveryState::Settled
                        } else {
                            DeliveryState::Acknowledged
                        }
                    );
                    assert!(!tx.confirmation_hold(&namespace, &attempt)?);
                    assert_eq!(tx.unresolved_attention_items(&namespace)?.len(), before.0);
                    assert_eq!(
                        tx.transaction.query_row(
                            "SELECT COUNT(*) FROM transition_facts",
                            [],
                            |row| row.get::<_, i64>(0)
                        )?,
                        before.1
                    );
                    Ok(())
                })
                .unwrap();
        }
    }
}
