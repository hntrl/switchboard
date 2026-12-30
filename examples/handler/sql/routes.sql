-- What starts the agent on a task, and on which thread. Run it once the `github` server is attached:
-- its events come from there. apply.py fills in the ${NAMES}.
--
-- Slack isn't here: a conversation goes straight to the agent, by channels/slack.py.
--
-- Every subscription that delivers to the handler selects the same four columns, which
-- channels/switchboard.py reads: the thread, the event, the thread that gets the final message if one
-- asked for it, and the prompt. `task` and `watch` make more of them.
--
-- Text from outside goes into a prompt as JSON, so it can't pass for the rest of the prompt.

-- The worker creates this too, when it starts.
CREATE TARGET TYPE IF NOT EXISTS mda VERSION 1
  TARGET OPTIONS (channel_url TEXT NOT NULL);

CREATE TARGET handler TYPE mda
  OPTIONS (channel_url = '${DEPLOYMENT_URL}/channels/switchboard/events');

-- What the owner's conversations, and other tasks, ask of a task.
CREATE SUBSCRIPTION thread_messages AS
  SELECT
    to_thread AS thread,
    _id AS event,
    reply_to,
    CASE WHEN reply_to IS NULL THEN 'A message' ELSE 'A message from ' || reply_to END
      || ' (event ' || _id || ').
Your thread: ' || to_thread || '
' || CASE WHEN reply_to IS NULL THEN 'Your final message goes to nobody.'
      ELSE 'Your final message goes back to ' || reply_to || '.' END || '

' || body AS prompt
  FROM thread.message
  PARTITION BY thread
  DELIVER TO handler;

-- What a task asked another for. The channel posts it itself if a Slack conversation asked.
CREATE SUBSCRIPTION answers AS
  SELECT
    reply_to AS thread,
    _id AS event,
    NULL::TEXT AS reply_to,
    'What you asked ' || thread || ' for (event ' || _id || ').
Your thread: ' || reply_to || '
Your final message goes to nobody.

' || CASE WHEN error IS NULL THEN coalesce(text, '')
      ELSE 'The run failed, and won''t go on by itself: ' || error END AS prompt
  FROM thread.run_ended
  WHERE reply_to LIKE 'task:%'
  PARTITION BY thread
  DELIVER TO handler;

-- A thread for the pull request: its run opens a Slack thread, adds the task and hands over. What it
-- asks of the task is asked for that Slack thread, so the answer goes there.
CREATE SUBSCRIPTION review_requests AS
  SELECT
    'github:' || repo || '#' || number AS thread,
    _id AS event,
    NULL::TEXT AS reply_to,
    'The owner was asked to review ' || repo || '#' || number || ' (event ' || _id || '): ' || url || '

This thread only hands over. Follow "A review request" in the board skill.' AS prompt
  FROM github.pull_request.review_requested
  WHERE reviewer = '${OWNER_GITHUB_LOGIN}'
  PARTITION BY thread
  DELIVER TO handler;
