CREATE TARGET TYPE agent VERSION 1 SUBSCRIPTION OPTIONS (prompt TEXT)

CREATE TARGET reporter TYPE agent

CREATE SUBSCRIPTION morning AS SELECT * FROM CRON('0 9 * * 1-5', 'America/Los_Angeles') DELIVER TO reporter WITH (prompt = 'Write it up.')

CREATE SUBSCRIPTION hourly AS SELECT * FROM cron('  0   * * * * ') DELIVER TO reporter

CREATE SUBSCRIPTION named AS SELECT t.scheduled_at FROM CRON('*/15 9-17 1,15 jan-Mar MON,wed', 'utc') t WHERE t._position > 1 PARTITION BY scheduled_at DELIVER TO reporter

ALTER SUBSCRIPTION hourly AS SELECT * FROM CRON('30 * * * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 0 9 * * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('@daily') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('') DELIVER TO reporter

ALTER SUBSCRIPTION hourly AS SELECT * FROM CRON('0 25 * * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('60 9 * * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 L * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 ? * MON#2') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 1,,2 * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 17-9 * * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('*/0 * * * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 30 2 *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS
  SELECT * FROM CRON('0 9 * * *', 'America/Los_Angelos')
  DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 * * *', 'PST8') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 * * *', '+02:00') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON() DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 * * *', 'UTC', 'x') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 * * *'), log DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 * * *'), CRON('0 17 * * *') DELIVER TO reporter

CREATE SUBSCRIPTION bad AS SELECT * FROM CRON('0 9 * * *') WHERE n = 1 DELIVER TO reporter

SELECT * FROM CRON('0 9 * * *')

CREATE PROJECTION days AS SELECT time_zone, count(*) AS n FROM CRON('0 9 * * *') GROUP BY time_zone

CREATE AGGREGATE last(row CRON('0 9 * * *')) (STATE = INT, INIT = 0, STEP = 'state + 1')

SELECT * FROM system.cron.ticked t JOIN CRON('0 9 * * *') c ON t._id = c._id

SELECT schedule, time_zone, scheduled_at FROM system.cron.ticked

INSERT INTO system.cron.ticked (schedule, time_zone, scheduled_at) VALUES ('0 9 * * *', 'UTC', '2026-01-01T09:00:00Z')
