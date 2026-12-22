class C
{
    void M()
    {
        _ = this switch
        {
            { P1: 1 }
            => true,
            (0, 1)
                => true,
            _
                    => false
        };

    }
}