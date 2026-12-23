-- Live event stream (ADR 0013 stage 2, `GET /v1/events`).
--
-- The dispatcher marks an event `streamable` when the channel policy of its
-- provider routes it to `sse`. Every replica then reads streamable events
-- by `(dispatched_at, domain_events_id)`: once for live fan-out to its own
-- SSE clients, and again to replay what a reconnecting client missed
-- (`Last-Event-ID`). No broker: the outbox is the log.

ALTER TABLE domain_events ADD COLUMN streamable BOOLEAN NOT NULL DEFAULT false;

CREATE INDEX idx_domain_events_stream
    ON domain_events(dispatched_at, domain_events_id)
    WHERE streamable;
