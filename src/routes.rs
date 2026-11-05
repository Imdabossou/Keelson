//! Puts a technician's visits for a day in order, starting from the first: the shortest order for up to nine stops, and
//! beyond that the nearest next with any crossings undone. Distances are straight lines, not roads.
//! Visits with no known location go last.
use crate::error::Result;
use chrono::NaiveDate;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

type Stop = (Uuid, Option<(f64, f64)>);

/// Straight-line distance over the Earth's surface, in kilometres.
pub fn km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let h = ((la2 - la1) / 2.0).sin().powi(2) + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    2.0 * 6371.0 * h.sqrt().asin()
}

const EXACT_UP_TO: usize = 9;

fn shortest<T: Copy>(route: &mut [(T, (f64, f64))]) {
    fn walk<T: Copy>(route: &mut [(T, (f64, f64))], at: usize, so_far: f64, best: &mut f64, best_order: &mut Vec<(T, (f64, f64))>) {
        if so_far >= *best {
            return;
        }
        if at == route.len() {
            *best = so_far;
            *best_order = route.to_vec();
            return;
        }
        for i in at..route.len() {
            route.swap(at, i);
            let leg = km(route[at - 1].1, route[at].1);
            walk(route, at + 1, so_far + leg, best, best_order);
            route.swap(at, i);
        }
    }
    if route.len() < 3 {
        return;
    }
    let (mut best, mut best_order) = (f64::MAX, route.to_vec());
    walk(route, 1, 0.0, &mut best, &mut best_order);
    route.copy_from_slice(&best_order);
}

/// Going to the nearest each time can leave a route crossing itself. Reversing a stretch that shortens it undoes that.
fn untangle<T: Copy>(route: &mut [(T, (f64, f64))]) {
    let mut better = true;
    while better {
        better = false;
        for i in 1..route.len() {
            for j in i + 1..route.len() {
                let before = route[i - 1].1;
                let now = km(before, route[i].1) + route.get(j + 1).map_or(0.0, |n| km(route[j].1, n.1));
                let then = km(before, route[j].1) + route.get(j + 1).map_or(0.0, |n| km(route[i].1, n.1));
                if then + 1e-9 < now {
                    route[i..=j].reverse();
                    better = true;
                }
            }
        }
    }
}

/// The order to visit in, with the distance from the stop before, starting from the first given.
pub fn order<T: Copy>(stops: &[(T, Option<(f64, f64)>)]) -> Vec<(T, Option<f64>)> {
    let mut left: Vec<(T, (f64, f64))> = stops.iter().filter_map(|(t, p)| p.map(|p| (*t, p))).collect();
    let mut route = vec![];
    if !left.is_empty() {
        route.push(left.remove(0));
        while !left.is_empty() {
            let here = route[route.len() - 1].1;
            let (i, _) = left.iter().enumerate().map(|(i, s)| (i, km(here, s.1))).fold((0, f64::MAX), |best, x| if x.1 < best.1 { x } else { best });
            route.push(left.remove(i));
        }
    }
    // A day's few visits can be tried in every order, which gives the shortest. Longer lists get a good order.
    if route.len() <= EXACT_UP_TO {
        shortest(&mut route);
    } else {
        untangle(&mut route);
    }
    let mut out: Vec<(T, Option<f64>)> = route.iter().enumerate().map(|(i, s)| (s.0, if i == 0 { None } else { Some(km(route[i - 1].1, s.1)) })).collect();
    out.extend(stops.iter().filter(|(_, p)| p.is_none()).map(|(t, _)| (*t, None)));
    out
}

pub async fn plan(c: &mut PgConnection, date: NaiveDate) -> Result<String> {
    let rows = sqlx::query(
        "select a.id, a.employee_id, b.latitude, b.longitude from service_appointments a join service_orders o on o.id = a.order_id join business_accounts b on b.id = o.party_id
         where a.starts_at::date = $1 and a.status = 'scheduled' order by a.employee_id, a.starts_at, a.id",
    )
    .bind(date)
    .fetch_all(&mut *c)
    .await?;
    let mut by_tech: Vec<(Uuid, Vec<Stop>)> = vec![];
    for r in &rows {
        let tech: Uuid = r.get("employee_id");
        let at = match (r.get::<Option<Decimal>, _>("latitude"), r.get::<Option<Decimal>, _>("longitude")) {
            (Some(la), Some(lo)) => Some((la.to_f64().unwrap_or(0.0), lo.to_f64().unwrap_or(0.0))),
            _ => None,
        };
        if by_tech.last().is_none_or(|x| x.0 != tech) {
            by_tech.push((tech, vec![]));
        }
        if let Some(last) = by_tech.last_mut() {
            last.1.push((r.get("id"), at));
        }
    }
    for (_, stops) in &by_tech {
        for (i, (id, dist)) in order(stops).into_iter().enumerate() {
            sqlx::query("update service_appointments set route_stop = $2, route_km = round($3::numeric, 2), version = version + 1 where id = $1")
                .bind(id)
                .bind(i as i32 + 1)
                .bind(dist.and_then(Decimal::from_f64_retain))
                .execute(&mut *c)
                .await?;
        }
    }
    Ok(format!("Planned {} visits for {} technicians.", rows.len(), by_tech.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_and_order_as_worked_by_hand() {
        // A degree of longitude at the equator is 111.19 km on a sphere of radius 6371.
        assert!((km((0.0, 0.0), (0.0, 1.0)) - 111.19).abs() < 0.01);
        // London to Edinburgh is about 534 km.
        assert!((km((51.5074, -0.1278), (55.9533, -3.1883)) - 534.0).abs() < 2.0);
        let stops = [("start", Some((0.0, 0.0))), ("far", Some((0.0, 5.0))), ("near", Some((0.0, 1.0))), ("unknown", None)];
        let seq: Vec<&str> = order(&stops).iter().map(|x| x.0).collect();
        assert_eq!(seq, ["start", "near", "far", "unknown"]);
        let dist = order(&stops);
        assert!(dist[0].1.is_none());
        assert!((dist[2].1.unwrap() - 444.8).abs() < 0.2, "four degrees on from the near one");
        assert!(dist[3].1.is_none());
        // Nearest first goes s, a, c, b: 7.2 degrees, with a long way back. The shortest starts the other way.
        let tangled = [("s", Some((0.0, 0.0))), ("a", Some((0.0, 1.0))), ("b", Some((0.0, -1.2))), ("c", Some((0.0, 3.0)))];
        let total = |r: &[(&str, Option<f64>)]| r.iter().filter_map(|x| x.1).sum::<f64>();
        let planned = order(&tangled);
        // s, b, a, c is 1.2 + 2.2 + 2 = 5.4 degrees.
        assert_eq!(planned.iter().map(|x| x.0).collect::<Vec<_>>(), ["s", "b", "a", "c"]);
        assert!((total(&planned) - 5.4 * 111.19).abs() < 1.0);
        // Past nine stops it can't try every order, but it still undoes a crossing: 0, 2, 1, 3 on a line becomes 0, 1, 2, 3.
        let mut line: Vec<(usize, (f64, f64))> = [0.0, 2.0, 1.0, 3.0].iter().enumerate().map(|(i, x)| (i, (0.0, *x))).collect();
        untangle(&mut line);
        assert_eq!(line.iter().map(|x| x.0).collect::<Vec<_>>(), [0, 2, 1, 3]);
    }
}
