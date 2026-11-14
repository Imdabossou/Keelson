# Custom fields, workflows and triggers
pages: r:custom_fields r:workflows r:workflow_transitions r:automation_rules r:automation_schedules r:email_templates

A custom field adds your own field to a screen: text, a number, a date, yes or no, or a choice from a list. It can be required and shown in lists, and a role can hide it or make it read only for some people, like any other field.
A workflow draws the stages a record passes through on one screen, such as sales orders or cases, first stage first. Workflow moves are the buttons that take a record from one stage to the next, and each can be kept to one role. Stages sit beside a document's own status, which still decides what reaches the books.
Triggers act when something happens to a record: it is created or changed, a field changes, it enters a stage, or an action such as release is used. A trigger can test one field against a value, then stop the change with a message, raise a task, send an email from a template, or call a webhook. Triggers only compare a field with a value; they run no code.
Automation schedules run work at set times: send a data export or a saved report by email, warn when a saved report finds something, or run a job such as raising contract bills, recurring documents, depreciation, revaluation or dunning letters.
