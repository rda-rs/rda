# Error index

One page per error code RDA reports: what the error means and what to do.
The code is in the log line of a failed handler or a stopped shard
(`error_code`), in the error `run` returns when the bot cannot start, and
in `rda::Error::code()`; the `docs` field and `Error::docs_url()` link to
the page.

The site lists the pages here, grouped: errors in handlers, and errors
that stop the bot or a shard. In the repository, every `<code>.md` file in
this folder is one page; `_template.md` is the template for a new one.
