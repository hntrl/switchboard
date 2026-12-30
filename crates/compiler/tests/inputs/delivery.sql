CREATE EVENT gong.transcript.created VERSION 1 (call_id BIGINT, body TEXT);
CREATE EVENT gong.transcript.updated VERSION 1 (call_id BIGINT, body TEXT, at TIMESTAMPTZ);

SHOW TARGETS;
SHOW TARGET TYPES;
SHOW KEYS;
SHOW DELIVERIES;

CREATE TARGET TYPE graph VERSION 1 TARGET OPTIONS (url TEXT NOT NULL, model TEXT DEFAULT 'it''s') SUBSCRIPTION OPTIONS (prompt TEXT, thread_id TEXT, budget DOUBLE PRECISION);
CREATE TARGET notes TYPE graph OPTIONS (url = 'http://a');

CREATE SUBSCRIPTION calls AS SELECT * FROM gong.transcript.* WHERE body IS NOT NULL PARTITION BY call_id DELIVER TO notes;
CREATE SUBSCRIPTION edits AS SELECT call_id + 1 AS n FROM gong.transcript.updated PARTITION BY n, at COALESCE AFTER 5 SECONDS DELIVER TO notes;
CREATE SUBSCRIPTION everything AS SELECT data FROM log DELIVER TO notes;

CREATE SUBSCRIPTION threads AS SELECT body FROM gong.transcript.* PARTITION BY call_id, body COALESCE AFTER 5 SECONDS DELIVER TO notes WITH (thread_id = body, budget = call_id);

SHOW TARGETS;
SELECT name, partition_by FROM system.subscriptions WHERE deliver_to = 'notes';
