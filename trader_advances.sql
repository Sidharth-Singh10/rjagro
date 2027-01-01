-- Run with writes paused and ON_ERROR_STOP. See TRADER_CREDIT_COLLECTIONS.md.
BEGIN;
LOCK TABLE public.ledger_accounts IN SHARE ROW EXCLUSIVE MODE;
DO $$
DECLARE
    seq regclass := pg_get_serial_sequence('public.ledger_accounts','account_id');
BEGIN
    IF EXISTS (
        SELECT 1 FROM public.ledger_accounts
        WHERE (account_id = 113 AND (name IS DISTINCT FROM 'Customer Advances'
                                    OR account_type IS DISTINCT FROM 'liability'))
           OR (account_id <> 113 AND lower(btrim(name)) = 'customer advances')
    ) THEN
        RAISE EXCEPTION 'Resolve Customer Advances account conflict before cutover';
    END IF;
    INSERT INTO public.ledger_accounts(account_id,name,account_type,current_balance)
    VALUES (113,'Customer Advances','liability',0)
    ON CONFLICT (account_id) DO NOTHING;
    -- Explicit IDs must not collide with later automatically assigned IDs.
    IF seq IS NOT NULL AND COALESCE(pg_sequence_last_value(seq),0) < 113 THEN
        PERFORM setval(seq,113,true);
    END IF;
END $$;
COMMIT;
