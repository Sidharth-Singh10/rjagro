use super::*;
use crate::handlers::credit_flow_tests::start_temp_postgres;

// No shared connection, credentials, or production records. The temporary
// cluster is removed on drop, even when an assertion fails.
#[tokio::test]
async fn visit_lifecycle() {
    let Some((url, _pg)) = start_temp_postgres() else {
        eprintln!("Install initdb and pg_ctl to run the visits integration test");
        return;
    };
    let db = sea_orm::Database::connect(url).await.unwrap();
    db.execute_unprepared(r#"
        CREATE TYPE batch_status AS ENUM ('open','live','closed');
        CREATE TYPE requirement_status AS ENUM ('pending','accept','decline');
        CREATE TABLE users(user_id int PRIMARY KEY);
        CREATE TABLE farms(farm_id int, name text, location text);
        CREATE TABLE farmers(farmer_id int, name text, address text);
        CREATE TABLE batches(batch_id int PRIMARY KEY, farm_id int, farmer_id int, line_id int, supervisor_id int,
            status batch_status, initial_bird_count int, current_bird_count int, start_date date, end_date date,
            created_at timestamptz DEFAULT now(), activated_at timestamptz, closed_at timestamptz, avg_body_weight numeric,
            bird_ledger_opening_count int, bird_ledger_reconciled_at timestamptz, bird_ledger_reconciled_by int);
        CREATE TABLE bird_count_history(record_id serial PRIMARY KEY,batch_id int,record_date date,
            additions int,deaths int,notes text,created_at timestamptz);
        CREATE TABLE batch_bird_movements(movement_id serial PRIMARY KEY,batch_id int,movement_type text,
            qty_change int,balance_after int,movement_date date,actor_id int,source_table text,source_id int,
            reverses_movement_id int,notes text,created_at timestamptz,UNIQUE(source_table,source_id,movement_type));
        CREATE TABLE batch_closure_summary(id serial,batch_id int,start_date date,end_date date,
            initial_chicken_count int,available_chicken_count int,revenue numeric,gross_profit numeric);
        CREATE TABLE batch_sales(id int,batch_id int,sale_date date,quantity numeric,avg_weight numeric);
        CREATE TABLE batch_sale_voids(sale_id int);
        CREATE TABLE items(item_code text,item_name text,item_category text,unit text);
        CREATE TABLE batch_requirements(requirement_id serial PRIMARY KEY,batch_id int,line_id int,
            supervisor_id int,item_code text,quantity numeric,status requirement_status,request_date date);
        CREATE TABLE batch_allocations(allocation_id int,requirement_id int,allocated_qty numeric,allocation_date date);
        CREATE TABLE batch_allocation_lines(allocation_line_id int,lot_id int);
        CREATE TABLE stock_receipts(lot_id int,item_code text);
        CREATE TABLE stock_returns(batch_id int,allocation_line_id int,return_date date,return_qty numeric);
    "#).await.unwrap();
    db.execute_unprepared(include_str!("../../visits_schema_additions.sql"))
        .await
        .unwrap();
    let tx = db.begin().await.unwrap();
    tx.execute_unprepared(r#"
        INSERT INTO users VALUES (1);
        INSERT INTO farms VALUES (1,'Test farm','Test village');
        INSERT INTO items VALUES ('TEST','Starter','feed','bags');
        INSERT INTO batches(batch_id,farm_id,farmer_id,line_id,supervisor_id,status,initial_bird_count,
            current_bird_count,start_date,end_date,bird_ledger_opening_count,bird_ledger_reconciled_at)
            VALUES(1,1,1,1,1,'open',100,99,'2025-01-01','2025-02-28',99,now());
        INSERT INTO bird_count_history(batch_id,record_date,deaths,additions) VALUES(1,'2025-01-01',1,0);
    "#).await.unwrap();
    let start = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
    let visit = |key: u128, version, deaths| Visit {
        request_id: uuid::Uuid::from_u128(key).to_string(),
        start,
        entries: vec![
            Observation {
                day: 1,
                version,
                legacy: 1,
                deaths,
                feed: 10.into(),
                weight: Some(55),
                notes: "ok".into(),
            },
            Observation {
                day: 2,
                version,
                legacy: 0,
                deaths: 0,
                feed: 12.into(),
                weight: None,
                notes: String::new(),
            },
        ],
    };
    for _ in 0..2 {
        save_in_tx(&tx, 1, 1, visit(1, 0, 4)).await.unwrap();
    }
    let data = snapshot(&tx, None).await.unwrap().0;
    assert_eq!(data["batches"][0]["current"], 96);
    assert_eq!(data["batches"][0]["legacy"]["1"], 1);
    assert_eq!(data["batches"][0]["entries"]["1"]["deaths"], 3);
    save_in_tx(&tx, 1, 1, visit(2, 1, 2)).await.unwrap();
    let nested = tx.begin().await.unwrap();
    assert!(save_in_tx(&nested, 1, 1, visit(3, 1, 8)).await.is_err());
    nested.rollback().await.unwrap();
    let nested = tx.begin().await.unwrap();
    assert!(save_in_tx(&nested, 1, 1, visit(4, 2, 150)).await.is_err());
    nested.rollback().await.unwrap();
    for _ in 0..2 {
        delivery_in_tx(
            &tx,
            1,
            1,
            Delivery {
                request_id: uuid::Uuid::from_u128(5).to_string(),
                start,
                day: 1,
                code: "TEST".into(),
                kg: 500.into(),
            },
        )
        .await
        .unwrap();
    }
    let batch = &snapshot(&tx, Some(1)).await.unwrap().0["batches"][0];
    assert_eq!(batch["current"], 98);
    assert_eq!(batch["receipts"].as_array().unwrap().len(), 1);
    assert_eq!(batch["receipts"][0]["status"], "Pending");
    assert!(batch["entries"]["2"]["balance"].is_null());
    tx.execute_unprepared("UPDATE batch_requirements SET status='accept';
        INSERT INTO batch_allocations SELECT 1,requirement_id,quantity,'2025-01-07' FROM batch_requirements;
        UPDATE batches SET status='closed', closed_at=now()").await.unwrap();
    let receipt = &snapshot(&tx, Some(1)).await.unwrap().0["batches"][0]["receipts"][0];
    assert_eq!(receipt["day"], 1);
    assert_eq!(receipt["kg"].as_f64(), Some(500.0));
    assert_eq!(receipt["status"], "Approved");
    let closed = snapshot(&tx, Some(1)).await.unwrap().0;
    assert_eq!(
        closed["batches"][0]["entries"]["2"]["balance"].as_f64(),
        Some(478.0)
    );
    assert_eq!(closed["standards"][24]["weight"], 1170);
    assert_eq!(closed["standards"][46]["weight"], 3125);
    assert_eq!(closed["standards"][48]["cumulative"], 6008);
    assert!(save_in_tx(&tx, 1, 1, visit(6, 2, 2)).await.is_err());
    tx.rollback().await.unwrap();
    assert!(batches::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    // Exercise the office handler against PostgreSQL's native status enum.
    db.execute_unprepared(
        "INSERT INTO batch_requirements VALUES
            (10,1,1,1,'TEST',0.02,'pending',CURRENT_DATE),
            (11,1,1,1,'TEST',1.00,'pending',CURRENT_DATE);
         INSERT INTO visit_feed_requests (request_id,requirement_id,delivery_date)
            SELECT gen_random_uuid(),requirement_id,CURRENT_DATE FROM batch_requirements;",
    )
    .await
    .unwrap();
    for id in [10, 11] {
        let response = crate::handlers::batch_requirements::decline_batch_requirement_handler(
            Path(id),
            State(db.clone()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let row = batch_requirements::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, RequirementStatus::Decline);
    }
    db.close().await.unwrap();
}
