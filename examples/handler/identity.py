"""Any API key in the LangSmith workspace gets in. Then `owner_only` refuses all but the owner's."""

from managed_deepagents import auth, define_identity

identity = define_identity(auth=auth.langsmith_api_key())
