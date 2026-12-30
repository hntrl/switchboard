-- The events that attaching the bridge defines, for tests that run without it.
CREATE EVENT slack.message.posted VERSION 1 (
  channel TEXT, channel_type TEXT, thread_ts TEXT, ts TEXT, sender TEXT, text TEXT, quoted TEXT
);
CREATE EVENT github.pull_request.review_requested VERSION 1 (
  repo TEXT, number BIGINT, title TEXT, url TEXT, reviewer TEXT
);
CREATE EVENT github.pull_request.commented VERSION 1 (
  repo TEXT, number BIGINT, title TEXT, url TEXT, sender TEXT, body TEXT
);
CREATE EVENT github.pull_request.merged VERSION 1 (
  repo TEXT, number BIGINT, title TEXT, url TEXT
);
