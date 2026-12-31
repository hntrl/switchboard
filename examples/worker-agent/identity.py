"""Who can start a run: only who has `MDA_INGRESS_SECRET`. A LangSmith key isn't enough."""

from managed_deepagents import define_identity

identity = define_identity(auth="backend")
