class C
{
    void M()
    {
        lock (null)
            foreach (var x in y)
            {
                /* ... */
            }
    }
}