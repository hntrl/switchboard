CREATE EVENT agent.a.x VERSION 1 (repo TEXT NOT NULL, number INT, ratio DOUBLE PRECISION, at TIMESTAMPTZ, wait INTERVAL, body JSONB, tags TEXT[])

INSERT INTO agent.a.x (repo, number, ratio, at, wait, body, tags) VALUES ('r', 1, 2, '2026-01-31T09:30:00+01:00', '1 hour 30 minutes', '{"a": [1]}', ARRAY['p'])

INSERT INTO agent.a.x IN RESPONSE TO ('e1', 'e2') (_id, _occurred_at, repo) VALUES ('mine', '2026-01-31', 'r')

INSERT INTO agent.a.x (repo) VALUES ('r') IN RESPONSE TO ('e1')

INSERT INTO agent.a.x VALUES ('r')

INSERT INTO agent.a.x (repo) SELECT 'r'

INSERT INTO agent.a.y (repo) VALUES ('r')

INSERT INTO agent.a.x (rep) VALUES ('r')

INSERT INTO agent.a.x (repo, repo) VALUES ('r', 's')

INSERT INTO agent.a.x (number) VALUES (1)

INSERT INTO agent.a.x (repo) VALUES (NULL)

INSERT INTO agent.a.x (repo, number) VALUES ('r')

INSERT INTO agent.a.x (repo, number) VALUES ('r', '1')

INSERT INTO agent.a.x (repo, number) VALUES ('r', 3000000000)

INSERT INTO agent.a.x (repo, at) VALUES ('r', 'yesterday')

INSERT INTO agent.a.x (repo, at) VALUES ('r', now())

INSERT INTO agent.a.x (repo, wait) VALUES ('r', '5 fortnights')

INSERT INTO agent.a.x (repo, body) VALUES ('r', 'high')

INSERT INTO agent.a.x (repo, tags) VALUES ('r', '{p}')

INSERT INTO agent.a.x (repo, _position) VALUES ('r', 1)

INSERT INTO agent.a.x (repo, _in_response_to) VALUES ('r', ARRAY['e1'])

INSERT INTO system.event.dropped (name) VALUES ('agent.a.x')

INSERT INTO agent.a.x (repo) VALUES ('unterminated)
