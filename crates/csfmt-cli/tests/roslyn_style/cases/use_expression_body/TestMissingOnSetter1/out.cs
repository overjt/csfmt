class C
{
    void Bar() { }

    int this[int i]
    {
        set
        {
            Bar();
        }
    }
}