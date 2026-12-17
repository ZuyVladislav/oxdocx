#let dc-style-ref(style, last, number, fallback) = {
  let current = here().page()
  let matches = query(<dc-field-heading>).filter(h => h.value.id == style or h.value.style == style)
  let on-page = matches.filter(h => h.location().page() == current)
  let previous = matches.filter(h => h.location().page() < current)
  let selected = if on-page.len() > 0 {
    if last { on-page.last() } else { on-page.first() }
  } else if previous.len() > 0 {
    previous.last()
  } else {
    matches.first(default: none)
  }
  if selected == none { fallback }
  else if number { selected.value.number.trim(".", repeat: true, at: end) }
  else { selected.value.title }
}

#let dc-toc(minimum, maximum, links) = {
  let entries = query(<dc-field-heading>).filter(h => minimum <= h.value.level and h.value.level <= maximum)
  for heading in entries {
    let data = heading.value
    let page-number = str(counter(page).at(heading.location()).first())
    let title = if data.number == "" { data.title } else { data.number + " " + data.title }
    let row = block(width: 100%, above: 0pt, below: 0pt, inset: (left: (data.level - minimum) * 10pt, top: 2pt, bottom: 2pt))[
      #grid(columns: (1fr, auto), column-gutter: 8pt, text(title), text(page-number))
    ]
    if links { link(heading.location(), row) } else { row }
  }
}
