// Vendor statements in the layouts the common UK accounting packages print, for trying the reader on.
const fs = require('fs');
const css = (font, extra='') => `<style>@page{size:A4;margin:14mm}body{font-family:${font};font-size:10pt;color:#111}h1{font-size:20pt;margin:0}table{border-collapse:collapse;width:100%}th,td{padding:4px 6px;text-align:left;vertical-align:top}.r{text-align:right}.top{display:flex;justify-content:space-between;margin-bottom:18px}.box{border:1px solid #888;padding:6px}.small{font-size:8pt;color:#444}${extra}</style>`;
const table = (heads, rows, right=[]) => `<table><thead><tr>${heads.map((h,i)=>`<th class="${right.includes(i)?'r':''}">${h}</th>`).join('')}</tr></thead><tbody>${rows.map(r=>`<tr>${r.map((c,i)=>`<td class="${right.includes(i)?'r':''}">${c}</td>`).join('')}</tr>`).join('')}</tbody></table>`;
const docs = {};

// 1. Outstanding-items statement in the style of a cloud package: amount, payments, balance left on each invoice.
docs.cloud_outstanding = css('Arial, sans-serif','th{border-bottom:1px solid #000}td{border-bottom:1px solid #ddd}') + `
<div class="top"><div><h1>STATEMENT</h1><p>Harbour Joinery Ltd<br>Unit 4, Quay Road<br>Bristol BS1 4QA</p></div>
<div><table style="width:auto"><tr><td>To Date</td><td>30 Nov 2026</td></tr><tr><td>Account Number</td><td>HARB01</td></tr><tr><td>VAT Number</td><td>GB 123 4567 89</td></tr></table><p>Northwind Timber Ltd<br>12 Mill Lane<br>Leeds LS1 2AB</p></div></div>
${table(['Date','Activity','Reference','Due Date','Invoice Amount','Payments','Balance GBP'],[
['3 Nov 2026','Invoice # INV-20417','PO-1188','3 Dec 2026','627.60','0.00','627.60'],
['10 Nov 2026','Invoice # INV-20455','PO-1201','10 Dec 2026','1,200.00','400.00','800.00'],
['14 Nov 2026','Credit Note # CN-0031','INV-20417','','-60.00','0.00','-60.00'],
['21 Nov 2026','Invoice # INV-20502','','21 Dec 2026','84.30','0.00','84.30'],
],[4,5,6])}
<p class="r"><b>BALANCE DUE GBP &nbsp; 1,451.90</b></p>
${table(['Current','< 1 Month','1 Month','2 Months','3 Months','Older','Total'],[['1,451.90','0.00','0.00','0.00','0.00','0.00','1,451.90']],[0,1,2,3,4,5,6])}
<p class="small">PAYMENT ADVICE &nbsp; To: Northwind Timber Ltd &nbsp; Customer: Harbour Joinery Ltd &nbsp; Amount Enclosed ________</p>`;

// 2. Activity statement in the same style: everything in the period, payments on their own rows, a running balance.
docs.cloud_activity = css('Arial, sans-serif','th{border-bottom:1px solid #000}td{border-bottom:1px solid #ddd}') + `
<div class="top"><div><h1>STATEMENT</h1><p>Harbour Joinery Ltd<br>Unit 4, Quay Road<br>Bristol BS1 4QA</p></div>
<div><table style="width:auto"><tr><td>From Date</td><td>1 Nov 2026</td></tr><tr><td>To Date</td><td>30 Nov 2026</td></tr><tr><td>VAT Number</td><td>GB 123 4567 89</td></tr></table><p>Northwind Timber Ltd</p></div></div>
${table(['Date','Activity','Reference','Due Date','Invoice Amount','Payments','Balance GBP'],[
['1 Nov 2026','Opening Balance','','','310.00','0.00','310.00'],
['3 Nov 2026','Invoice # INV-20417','PO-1188','3 Dec 2026','627.60','','937.60'],
['6 Nov 2026','Payment on Invoice # INV-20390','BACS','','','310.00','627.60'],
['10 Nov 2026','Invoice # INV-20455','PO-1201','10 Dec 2026','1,200.00','','1,827.60'],
['14 Nov 2026','Credit Note # CN-0031','INV-20417','','-60.00','','1,767.60'],
['18 Nov 2026','Payment on Invoice # INV-20455','Faster payment','','','400.00','1,367.60'],
['21 Nov 2026','Invoice # INV-20502','','21 Dec 2026','84.30','','1,451.90'],
],[4,5,6])}
<p class="r"><b>BALANCE DUE GBP &nbsp; 1,451.90</b></p>`;

// 3. Desktop-package style: debit and credit columns, no running balance, type codes, an aged box at the foot.
docs.desktop_debit_credit = css('"Courier New", monospace','th{border-top:1px solid #000;border-bottom:1px solid #000}') + `
<div class="top"><div><b>Northwind Timber Ltd</b><br>12 Mill Lane<br>Leeds<br>LS1 2AB<br>VAT Reg No: 123 4567 89</div><div><h1>Statement</h1></div></div>
<div class="top"><div class="box">Harbour Joinery Ltd<br>Unit 4, Quay Road<br>Bristol<br>BS1 4QA</div><div class="box">Account Ref: HARB01<br>Date: 30/11/2026<br>Page: 1</div></div>
<p>All values are shown in Pound Sterling</p>
${table(['Date','Ref','Details','Debit','Credit'],[
['03/11/2026','20417','Goods/Services','627.60',''],
['06/11/2026','BACS','Payment on Account','','310.00'],
['10/11/2026','20455','Goods/Services','1,200.00',''],
['14/11/2026','CR31','Credit - damaged boards','','60.00'],
['18/11/2026','','Sales Receipt','','400.00'],
['21/11/2026','20502','Carriage 2 pallets','84.30',''],
],[3,4])}
<br><br>
${table(['Current','Period 1','Period 2','Period 3','Older','Amount Due'],[['£ 1,141.90','£ 0.00','£ 0.00','£ 0.00','£ 0.00','£ 1,141.90']],[0,1,2,3,4,5])}`;

// 4. Open-item statement in the style of a small-business package: the number sits inside a description, with its due date.
docs.small_open_item = css('Helvetica, Arial, sans-serif','th{background:#dde;}') + `
<div class="top"><div><b>Northwind Timber Ltd</b><br>12 Mill Lane, Leeds LS1 2AB<br>accounts@northwindtimber.example<br>VAT Registration No.: GB123456789</div><div><h1>Statement</h1></div></div>
<div class="top"><div>TO<br>Harbour Joinery Ltd<br>Unit 4, Quay Road<br>Bristol BS1 4QA</div><div><table style="width:auto"><tr><td>STATEMENT NO.</td><td>1047</td></tr><tr><td>DATE</td><td>30/11/2026</td></tr><tr><td>TOTAL DUE</td><td>£1,451.90</td></tr><tr><td>ENCLOSED</td><td></td></tr></table></div></div>
${table(['DATE','DESCRIPTION','AMOUNT','OPEN AMOUNT'],[
['03/11/2026','Invoice #20417: Due 03/12/2026.','627.60','627.60'],
['10/11/2026','Invoice #20455: Due 10/12/2026.','1,200.00','800.00'],
['14/11/2026','Credit Memo #31.','-60.00','-60.00'],
['21/11/2026','Invoice #20502: Due 21/12/2026.','84.30','84.30'],
],[2,3])}
${table(['Current Due','1-30 Days Past Due','31-60 Days Past Due','61-90 Days Past Due','90+ Days Past Due','Amount Due'],[['1,451.90','0.00','0.00','0.00','0.00','£1,451.90']],[0,1,2,3,4,5])}`;

// 5. Balance-forward statement from the same sort of package: a running balance and a brought-forward row.
docs.small_balance_forward = css('Helvetica, Arial, sans-serif','th{background:#dde;}') + `
<div class="top"><div><b>Northwind Timber Ltd</b><br>12 Mill Lane, Leeds LS1 2AB<br>VAT Registration No.: GB123456789</div><div><h1>Statement</h1></div></div>
<div class="top"><div>TO<br>Harbour Joinery Ltd</div><div><table style="width:auto"><tr><td>STATEMENT NO.</td><td>1048</td></tr><tr><td>DATE</td><td>30/11/2026</td></tr><tr><td>TOTAL DUE</td><td>£1,451.90</td></tr></table></div></div>
${table(['DATE','ACTIVITY','AMOUNT','BALANCE'],[
['31/10/2026','Balance Forward','','310.00'],
['03/11/2026','Invoice #20417','627.60','937.60'],
['06/11/2026','Payment','-310.00','627.60'],
['10/11/2026','Invoice #20455','1,200.00','1,827.60'],
['14/11/2026','Credit Memo #31','-60.00','1,767.60'],
['18/11/2026','Payment #BACS 4471','-400.00','1,367.60'],
['21/11/2026','Invoice #20502','84.30','1,451.90'],
],[2,3])}`;

// 6. A spreadsheet somebody keeps: number first, pound signs, a credit in brackets, paid and outstanding.
docs.spreadsheet = css('Calibri, Arial, sans-serif','th,td{border:1px solid #999}') + `
<p><b>NORTHWIND TIMBER LTD</b> — 12 Mill Lane, Leeds LS1 2AB — VAT no. GB 123 4567 89</p>
<p>Customer statement for: Harbour Joinery Ltd &nbsp;&nbsp; Statement date: 30th November 2026</p>
${table(['Invoice No','Invoice Date','Due Date','Your PO','Amount','Paid','Outstanding'],[
['NT/20417','03/11/26','03/12/26','1188','£627.60','£0.00','£627.60'],
['NT/20455','10/11/26','10/12/26','1201','£1,200.00','£400.00','£800.00'],
['CN/0031','14/11/26','','1188','(£60.00)','£0.00','(£60.00)'],
['NT/20502','21/11/26','21/12/26','','£84.30','£0.00','£84.30'],
],[4,5,6])}
<p class="r"><b>Total outstanding: £1,451.90</b></p><p>Please pay by BACS to sort code 00-00-00 account 12345678. Thank you.</p>`;

// 7. A big-system statement: document types as codes, credits with a trailing minus, dates as 03-Nov-26.
docs.big_system = css('"Courier New", monospace','th{border-bottom:1px dashed #000}') + `
<div class="top"><div>NORTHWIND TIMBER LTD<br>12 MILL LANE<br>LEEDS LS1 2AB</div><div>STATEMENT OF ACCOUNT<br>Statement Date : 30-Nov-26<br>Customer No    : 100482<br>Page 1 of 1</div></div>
<p>HARBOUR JOINERY LTD, UNIT 4 QUAY ROAD, BRISTOL BS1 4QA</p>
${table(['Doc Date','Doc No','Type','Your Ref','Due Date','Original Amt','Remaining Amt'],[
['03-Nov-26','9000020417','IN','PO1188','03-Dec-26','627.60','627.60'],
['10-Nov-26','9000020455','IN','PO1201','10-Dec-26','1,200.00','800.00'],
['14-Nov-26','9100000031','CM','PO1188','14-Nov-26','60.00-','60.00-'],
['18-Nov-26','1400007712','PY','BACS','18-Nov-26','25.00-','25.00-'],
['21-Nov-26','9000020502','IN','','21-Dec-26','84.30','84.30'],
],[5,6])}
<p>Total Amount Due GBP &nbsp;&nbsp;&nbsp; 1,426.90</p>
<p>Not Due 1,426.90 &nbsp; 1-30 Days 0.00 &nbsp; 31-60 Days 0.00 &nbsp; Over 60 Days 0.00</p>`;

// 8. Two pages: the headings repeat, and a carried-forward figure sits at the turn.
const many = []; let run = 0;
for (let i = 1; i <= 46; i++) { const a = 40 + i * 3.15; run += a; many.push([`${String((i % 28) + 1).padStart(2,'0')}/10/2026`, `SI`, `${61000 + i}`, `Goods order ${700 + i}`, a.toFixed(2), '', run.toFixed(2).replace(/\B(?=(\d{3})+(?!\d))/g, ',')]); }
docs.two_pages = css('Arial, sans-serif','th{border-bottom:1px solid #000} thead{display:table-header-group} td{padding:5px 6px}') + `
<div class="top"><div><b>Northwind Timber Ltd</b><br>VAT Reg No: GB 123 4567 89</div><div><h1>Statement</h1>Statement Date: 31/10/2026<br>Account: HARB01</div></div>
${table(['Date','Type','No','Details','Debit','Credit','Balance'], many, [4,5,6])}
<p class="r"><b>Balance Outstanding &nbsp; £${run.toFixed(2).replace(/\B(?=(\d{3})+(?!\d))/g, ',')}</b></p>`;

for (const [k, v] of Object.entries(docs)) fs.writeFileSync(`${k}.html`, `<!doctype html><meta charset="utf-8">${v}`);
console.log(Object.keys(docs).join(' '), run.toFixed(2));
