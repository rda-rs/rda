# User error

Code: `user` · `ErrorKind::User` · shown to the user as written

## What happens

A handler refused or corrected something for the person who used the
bot, such as "There is no tag `faq`." RDA shows the text as is (prefixed
with ❌) and logs it at INFO. You create these errors yourself:

- `rda::bail!("..")` returns one at once;
- `rda::ensure!(condition, "..")` returns one when the condition is false;
- `.or_user("..")` turns a `None` or an `Err` into one;
- `Error::user("..")` builds one as a value.

```rust
# let tags = std::collections::HashMap::<String, String>::new();
# let name = String::new();
let text = tags
    .get(&name)
    .or_user(format!("There is no tag `{name}`."))?;
```

## What to do

Nothing: this is the normal way to say no. Never put internal details
(paths, tokens, SQL, error dumps) in a user error, since it is shown
exactly as written. `anyhow::bail!` is a different macro: it makes an
[internal error](internal.md).

See also: [Errors](../commands.md#errors).
