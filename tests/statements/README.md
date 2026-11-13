Vendor statements for trying the statement reader on, laid out the way common accounting packages print them:
what is left of each invoice, everything in a period with a running balance, debit and credit columns, a number
inside a description, a spreadsheet with ruled cells, a big system's codes and trailing minus signs, and two pages.
The company names and figures are made up.

`make.cjs` writes each as HTML. From those: the PDF is the page printed by a browser, `.txt` is `pdftotext -layout`
of it, `.ocr.txt` is Tesseract (`--psm 6 -c preserve_interword_spaces=1`) on a clean picture of the page, and
`.photo.txt` is the same on a small, tilted, blurred, noisy JPEG of it. The text files are what the unit tests in
`src/statement_read.rs` read; the PDF and the JPEG kept here go through the whole reader in `tests/it/reader.rs`.
