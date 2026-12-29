---
title: swb docs
description: List, read and search these docs in a terminal, without a network.
---

`swb docs` has every page of this site built in, so it works offline and matches the version of `swb` you have. It prints Markdown, which suits an agent as well as a person.

## List the pages

```sh
swb docs
```

Each line is a page's name and what it's about.

## Read a page

```sh
swb docs read guide/subscriptions
```

Add a heading to print only that section and what's under it. It's written as in a link to it, in lower case with hyphens:

```sh
swb docs read guide/events#define-a-type
```

A page's path in the repo works too, such as `docs/spec.md`. If there's no such page or section, the error says what's there.

## Search

```sh
swb docs search lease token
```

This finds the sections that have every word, in any case and in any order. A word also matches longer ones that start with it, so `lease` finds `leases`. Sections with the words in their heading come first.

Each result is a section you can pass to `swb docs read`, with a line from it. A search prints up to ten.

## Give it to an agent

The server already sends its SQL guide to every agent that connects, with a list of these pages at the end. An agent that can run commands can use `swb docs` to look up the rest.
