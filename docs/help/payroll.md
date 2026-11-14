# Payroll
pages: r:payroll_employees r:pay_runs r:rti_submissions r:payroll_rates report:payslips report:p32 report:p60 report:pension_assessment r:minimum_wages

Add people as employees, then set up their pay as payroll employees: tax code, NI category, pay and pension. Make a pay run for each pay date, check it, and post it.
The FPS goes to HMRC from HMRC submissions. Payslips, payments due to HMRC (P32), end of year figures (P60) and pension auto-enrolment are reports.
Overtime: tick it on a time entry, key the hours on the pay run, or set Hours in a week before timesheet hours become overtime on the payroll employee. With that set, approved timesheet hours past that number in a Monday to Sunday week are paid at the overtime rate without anyone marking them, even when the week falls across two pay runs.
Minimum wage: where someone's pension is paid by salary sacrifice, calculating a pay run stops if what is left would be below the minimum wage for their age. It uses their contracted hours a week if they are on a salary (five days at their hours a day when that is blank) and the hours paid if they are paid by the hour. The rates by age are under Minimum wage, loaded with the UK rates. To clear it, correct their hours or pay their pension another way.
CIS: a limited company that has tax held back by its customers under the Construction Industry Scheme can tick the box for it in Settings, under Payroll. The P32 then takes each month's amount off what is due and the EPS claims it.
