CREATE EVENT agent.triage.verdict VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL, reason TEXT, UNIQUE (repo, number))

CREATE EVENT agent.triage.verdict VERSION 1 (repo TEXT)

CREATE EVENT verdict VERSION 1 (repo TEXT)

CREATE EVENT log VERSION 1 ()

CREATE EVENT system.event.created VERSION 2 (name TEXT)

CREATE EVENT agent.a.woke VERSION 1 ()

CREATE EVENT "Agent"."Weird Name"."select" VERSION 1 ("threadTs" TEXT, "case" INT)

CREATE EVENT agent.a."b.c" VERSION 1 ()

CREATE EVENT agent.a.x (repo TEXT)

CREATE EVENT agent.a.x VERSION 0 (repo TEXT)

CREATE EVENT agent.a.x VERSION 1 (_id TEXT)

CREATE EVENT agent.a.x VERSION 1 (repo TEXT, repo INT)

CREATE EVENT agent.a.x VERSION 1 (repo VARCHAR(20))

CREATE EVENT agent.a.x VERSION 1 (at TIMESTAMP)

CREATE EVENT agent.a.x VERSION 1 (at DATE[])

CREATE EVENT agent.a.x VERSION 1 (shape GEOMETRY)

CREATE EVENT agent.a.x VERSION 1 (repo TEXT UNIQUE)

CREATE EVENT agent.a.x VERSION 1 (n INT DEFAULT 5)

CREATE EVENT agent.a.x VERSION 1 (repo TEXT, UNIQUE (repo))

CREATE EVENT agent.a.y VERSION 1 (body JSONB, UNIQUE (body))

CREATE EVENT agent.a.y VERSION 1 (n INT CHECK (n))

CREATE EVENT agent.a.y VERSION 1 (n INT CHECK (_position > 1))

CREATE TABLE notes (body TEXT)

CREATE SUBSCRIPTION s AS SELECT * FROM log

UPDATE log SET data = NULL

DELETE FROM log

EXPLAIN SELECT 1
