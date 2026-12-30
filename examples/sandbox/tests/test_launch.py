from launch import sandbox

SETTINGS = {
    "AGENT_ASSISTANT": "agent",
    "AGENT_URL": "https://agent.example.com",
    "GITHUB_TOKEN": "github-secret",
    "LANGSMITH_API_KEY": "langsmith-secret",
    "SLACK_APP_TOKEN": "slack-secret",
    "SWITCHBOARD_AGENT_TOKEN": "agent-secret",
    "SWITCHBOARD_OBSERVER_TOKEN": "observer-secret",
}


def test_only_what_the_proxy_asks_for_is_in_the_sandbox() -> None:
    options = sandbox(SETTINGS)
    environment = options["run_config"].pop("env_vars")
    rules = options.pop("proxy_config")["rules"]
    # Whoever can read the sandbox sees the rest.
    assert "secret" not in str(options)
    inside = {name for name, value in environment.items() if "secret" in value}
    assert inside == {"SWITCHBOARD_AGENT_TOKEN", "SWITCHBOARD_OBSERVER_TOKEN"}
    added = {rule["match_hosts"][0]: rule["headers"][0]["value"] for rule in rules}
    assert added == {
        "api.github.com": "Bearer github-secret",
        "slack.com": "Bearer slack-secret",
        "agent.example.com": "langsmith-secret",
    }


def test_it_starts_without_slack() -> None:
    rules = sandbox({**SETTINGS, "SLACK_APP_TOKEN": ""})["proxy_config"]["rules"]
    assert [rule["name"] for rule in rules] == ["github", "agent"]
