# Running the system: imports, webhooks, emails and background work
pages: page:system r:data_imports r:job_runs r:email_log r:webhook_endpoints r:webhook_deliveries r:invites page:assistant

The system monitor shows whether everything is running, what is waiting to go out, the background work, and who is signed in. Background work lists each scheduled job and what it said. Emails sent lists every email, who it went to and what went wrong with any that failed.
A data import loads a CSV file into a screen, such as customers or items: map each of your columns to a field, or give a value to use every time, then Import a file. Data exports go the other way, and can run on a schedule.
Webhooks tell another system when something happens in Keelson, signed with a secret it can check. Send a test tries one. Webhook deliveries shows each one sent, how many tries it took, and the answer or the problem.
Invitations lists who has been asked to join, with their role, and whether they have accepted. The Assistant page switches Ask Keelson on or off for the company and, where the server allows, downloads or removes the model it uses.
