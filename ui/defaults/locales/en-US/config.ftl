### The Config page. Names in braces with a dollar sign, such as { "{ $name }" }, are filled in by the page.

## Placeholders

config-placeholders-own = Yours
config-placeholders-own-help = Write { "`{{name}}`" } in a template, and egregore puts your text there. A placeholder in Global works in every project, and one in a project replaces the one in Global with the same name.
config-placeholders-shipped = From egregore
config-placeholders-from-global = From Global
config-placeholder-add = placeholders
config-placeholder-add-hint = Name, such as team
config-placeholder-text = The text of { $name }
config-placeholder-delete = Delete
config-placeholder-delete-label = Delete the placeholder { $name }

config-placeholder-column-name = Placeholder
config-placeholder-column-text = Text
config-placeholder-column-meaning = What egregore puts there
config-placeholder-column-used = Used in
config-placeholder-places =
    { $count ->
        [one] { $count } place
       *[other] { $count } places
    }

## Templates

config-template-pull-request = Pull request
config-template-snag = Snag
config-template-comment-signature = Comment signature
config-template-link = { $template } template
config-template-from-global = From Global
config-template-from-egregore = From egregore
config-template-reset = Undo the edits here
config-template-unfilled = Nothing fills in { $placeholders }. Add it on the Placeholders page, or take it out.
config-template-comment-signature-help =
    Agents end every comment that they post on an issue or a change with this text. egregore adds a hidden tag after it, to tell an agent's comments from yours. If the text is empty, comments have no visible signature.

## Prompts

config-reader-implementation = Implementing agent
config-reader-reviewer = Reviewer
config-reader-spec = Spec agent
config-reader-issue = Agents of an issue
config-reader-aeon = Aeon
config-reader-every = Every agent
config-reader-hook = Sessions with egregore's hooks
config-reader-judge = Judge
config-reader-skill = Skills
