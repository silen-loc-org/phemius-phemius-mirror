# Product: Reuse chat library snapshot

## Problem

When the assistant makes several music-library lookups to answer one request, it repeatedly rebuilds the same isolated data copy. Loading its rows individually also uses avoidable server work.

## Success metric

Within one request, the assistant builds at most one isolated data copy regardless of tool-call count; a separate request always gets a fresh copy. Preserve query results, and reduce the initial copy time for a 20,000-track library by at least 25% from the current baseline.

## Announcement — the blog post before the feature

Library lookups within one request now share a fresh, isolated view of the music library, reducing repeated setup work. New requests still get current library data, and query results and the SQL workspace behave as before.

## Screens

No UI.
