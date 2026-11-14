# Reading a bill from a photo or PDF
pages: ~r:ap_bills ~r:vendors

On a new bill, Read a document takes a photo, scan or PDF of the vendor's bill and fills in the vendor, their reference, dates and the tax code. Each line of the bill is copied across, with its quantity and price, when the lines come to the amount before tax the bill prints; when they do not, that amount goes on one line. It reads the first ten pages of a PDF, or four of a scan. Everything it fills in is marked: check it against the paper before you create the bill. The document is attached to the bill when it is created.
