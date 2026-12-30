"""What it learns about how the owner works. Tasks are events, not memories."""

from managed_deepagents import MemoryLayer, define_memory

memory = define_memory(agent=MemoryLayer())
