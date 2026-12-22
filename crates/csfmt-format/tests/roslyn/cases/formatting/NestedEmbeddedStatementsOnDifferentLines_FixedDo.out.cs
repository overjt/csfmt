class C
{
    void M()
    {
        unsafe
        {
            fixed (int* p = &i)
                do
                {
                    /* ... */
                } while (true);
        }
    }
}