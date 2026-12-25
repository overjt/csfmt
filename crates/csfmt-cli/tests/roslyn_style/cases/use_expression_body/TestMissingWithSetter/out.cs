class C
{
    int Bar() { return 0; }

    int this[int i]
    {
        get
        {
            return Bar();
        }

        set
        {
        }
    }
}