-- Read recent retained delivery state within one repository in stable order.
CREATE INDEX notify_outbox_history ON notify_outbox (
    repo, coalesce(sent_ms, dropped_ms, created_ms) DESC, id DESC
);
