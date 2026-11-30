A paragraph with `inline code`, **bold**, *italic*, ***both***, ~~struck~~ and a
[link to the docs](https://github.com/noahbclarkson/rgitui) plus a bare URL
https://example.com/a/very/long/path/that/keeps/going/and/going/without/a/break and
a token_with_no_breaks_at_all_ThisIsAVeryLongIdentifierThatShouldWrapOrScrollSomehow.

## Heading with `code` in it

### Third-level heading

**Bold lead-in:** text that follows the lead-in and wraps onto a second line in
a narrow panel so we can see the hanging indent.

- `cargo clippy --workspace --all-targets -D warnings`: clean.
- **Bold item** with `code` inside **bold `nested` code**.
- Tests: rgitui_git 417, rgitui_workspace 772, all passing.
  - Nested item one with `error_message`.
  - Nested item two.
    1. Deep ordered one
    2. Deep ordered two
- [x] Task done
- [ ] Task open

1. First ordered
2. Second ordered with a [link](https://example.com)

> A block quote with `code` and **bold** inside.
>
> > A nested quote.

```rust
fn main() {
    let very_long_line = "this line is longer than the panel is wide and must scroll rather than wrap";
    println!("{very_long_line}");
}
```

```
plain fenced block without a language
```

    indented code block

| Crate | Tests | Status |
|---|---:|:---:|
| rgitui_git | 417 | `ok` |
| rgitui_workspace_with_a_long_name | 772 | **ok** |

Press <kbd>Ctrl</kbd>+<kbd>C</kbd> to copy. H<sub>2</sub>O and x<sup>2</sup>.<br>
After a br.

<details>
<summary>Click to expand</summary>

Hidden content with `code`.

</details>

![screenshot alt text](https://user-images.githubusercontent.com/1/abc.png)

Closes #92, see also 17c9e9a and noahbclarkson/rgitui#91.

---

Co-authored-by: Someone <someone@example.com>

> [!NOTE]
> An alert with `code` in it.

> [!CAUTION]
> Destructive.

###### Sixth-level heading
